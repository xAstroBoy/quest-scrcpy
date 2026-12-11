//! "Flat view" source: the whole undistorted Quest view (home environment +
//! panels), captured on-device by the embedded `FlatStream` agent and piped to
//! us over `adb exec-out` as H.264. No client-side lens de-warp — the device
//! composites it flat for us (the casting view).
//!
//! Wire format from the agent: `[u32 w][u32 h]` then repeated `[u32 len][AnnexB AU]`.

use crate::adb;
use crate::decoder::{Frame, H264Decoder};
use crate::recorder::ClipEncoder;
use crate::stream::{FrameSlot, Status};
use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Packets the pipe reader may run ahead of video decode: about 2 s of stream.
/// Past that it waits, which pushes back on the agent instead of growing memory.
const PACKET_BACKLOG: usize = 256;
/// Wait between attempts to open the audio output after one fails.
const AUDIO_RETRY: Duration = Duration::from_secs(2);

/// `(kind, data)` as read by [`read_packet`].
type Packet = (u8, Vec<u8>);

/// GUI -> flat-thread recording commands.
enum FlatRec {
    Start(PathBuf),
    Stop,
}

/// Append a diagnostic line to `quest-scrcpy-flat.log` (the release GUI has no
/// console, so audio/stream issues need a file to land in). Best-effort.
fn flat_log(msg: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("quest-scrcpy-flat.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{msg}");
    }
    eprintln!("[flat] {msg}");
}

use rayon::prelude::*;

/// RGBA (decoder output) -> BGRA (what [`ClipEncoder`] wants).
fn rgba_to_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; rgba.len()];
    out.par_chunks_exact_mut(4)
        .zip(rgba.par_chunks_exact(4))
        .for_each(|(dst, src)| {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        });
    out
}

/// The on-device agent, baked into the binary (built from `agent/` — see
/// `agent/src/com/questflat/FlatStream.java`). Pushed and run like scrcpy's jar.
const AGENT: &[u8] = include_bytes!("../assets/quest-flat-agent.jar");
const AGENT_DEVICE_PATH: &str = "/data/local/tmp/quest-flat-agent.jar";
const AGENT_MAIN: &str = "com.questflat.FlatStream";

#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

fn adb_cmd(args: &[&str]) -> Command {
    let mut cmd = Command::new(adb::adb_path());
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(NO_WINDOW);
    }
    cmd
}

/// Write the embedded agent jar to the device. Must precede each agent launch.
fn push_agent(serial: &str) -> Result<()> {
    let mut tmp = std::env::temp_dir();
    tmp.push("quest-flat-agent.jar");
    std::fs::write(&tmp, AGENT).with_context(|| "writing temp flat agent")?;
    let tmp_str = tmp.to_string_lossy().to_string();
    let status = adb_cmd(&["-s", serial, "push", &tmp_str, AGENT_DEVICE_PATH])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("adb push flat agent failed")?;
    if !status.success() {
        bail!("adb push flat agent returned {status}");
    }
    Ok(())
}

/// Kill any lingering device-side agent so a (re)connect never runs two at once
/// (two VirtualDisplays can wedge the headset). Best-effort.
fn kill_device_agent(serial: &str) {
    let _ = adb_cmd(&["-s", serial, "shell", "pkill", "-f", AGENT_MAIN])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Launch the agent over `adb exec-out` (binary stdout = the H.264 stream).
fn spawn_agent(
    serial: &str,
    w: u32,
    h: u32,
    bitrate: u32,
    fps: u32,
    audio: bool,
    video: bool,
) -> Result<Child> {
    let a = if audio { 1 } else { 0 };
    let v = if video { 1 } else { 0 };
    let fix = adb::FIX_CODEC_CRASH;
    let shell = format!(
        "{fix} CLASSPATH={AGENT_DEVICE_PATH} app_process /system/bin {AGENT_MAIN} -w {w} -h {h} -b {bitrate} -f {fps} -a {a} -v {v}"
    );
    adb_cmd(&["-s", serial, "exec-out", &shell])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn flat agent via adb exec-out")
}

/// Forward the agent's stderr (its logs) to ours for diagnosis.
fn drain_stderr(child: &mut Child) {
    if let Some(err) = child.stderr.take() {
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader};
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                eprintln!("[flat-agent] {line}");
            }
        });
    }
}

/// Skip any stdout preamble (ART/linker warnings) up to the `QFLT` magic, then
/// read the 8-byte `[w][h]` header.
fn read_dims<R: Read>(r: &mut R) -> Result<(u32, u32)> {
    let magic = b"QFLT";
    let mut window = [0u8; 4];
    let mut scanned = 0u32;
    loop {
        let mut byte = [0u8; 1];
        r.read_exact(&mut byte).context("scanning for flat stream magic")?;
        window.rotate_left(1);
        window[3] = byte[0];
        scanned += 1;
        if &window == magic {
            break;
        }
        if scanned > 65536 {
            bail!("no QFLT magic found in agent stdout preamble");
        }
    }
    let mut hdr = [0u8; 8];
    r.read_exact(&mut hdr).context("reading flat stream header")?;
    let w = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let h = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        bail!("implausible flat stream dims {w}x{h}");
    }
    Ok((w, h))
}

/// Read one `[u8 kind][u32 len][data]` packet. kind: 0 = video access unit,
/// 1 = audio AAC frame, 2 = audio AAC codec config. None on clean EOF.
fn read_packet<R: Read>(r: &mut R) -> Result<Option<Packet>> {
    let mut kind = [0u8; 1];
    match r.read_exact(&mut kind) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let mut lenbuf = [0u8; 4];
    r.read_exact(&mut lenbuf).context("reading packet length")?;
    let len = u32::from_be_bytes(lenbuf) as usize;
    if len == 0 || len > 64_000_000 {
        bail!("bad packet length {len}");
    }
    let mut data = vec![0u8; len];
    r.read_exact(&mut data).context("reading packet")?;
    Ok(Some((kind[0], data)))
}

/// What the pipe reader hands the decode loop.
struct PipeChannels {
    /// Video access units (and the pipe's end/error), latency-guarded.
    video: Receiver<Result<Vec<u8>>>,
    /// Every audio packet, for muxing into a recording.
    audio: Receiver<Packet>,
}

/// Read the agent's pipe on its own thread and play audio on another. Audio and
/// video share the pipe, so the reader must never wait on video decode: audio
/// would starve with it. Video that decode can't keep up with is dropped (see
/// [`LagGuard`](crate::pacing::LagGuard)) instead of queuing up as lag.
fn spawn_pipe_reader<R: Read + Send + 'static>(
    mut pipe: R,
    fps: u32,
    audio_output_device: String,
) -> Result<PipeChannels> {
    let (play_tx, play_rx) = unbounded::<Packet>();
    std::thread::Builder::new()
        .name("flat-audio".into())
        .spawn(move || play_audio(play_rx, &audio_output_device))
        .context("spawn flat audio thread")?;

    // About half a second of video may wait for decode before we skip ahead.
    let max_lag = (fps as usize / 2).max(8);
    let (video_tx, video_rx) = bounded(PACKET_BACKLOG);
    let (rec_tx, rec_rx) = unbounded::<Packet>();
    std::thread::Builder::new()
        .name("flat-pipe".into())
        .spawn(move || {
            let mut guard = crate::pacing::LagGuard::new(max_lag);
            let mut reported = 0u64;
            loop {
                match read_packet(&mut pipe) {
                    Ok(Some((0, au))) => {
                        if !guard.admit(&au, video_tx.len()) {
                            if guard.dropped >= reported + 30 {
                                reported = guard.dropped;
                                flat_log(&format!("decode behind: skipped {} frames to stay live", guard.dropped));
                            }
                            continue;
                        }
                        if video_tx.send(Ok(au)).is_err() {
                            break;
                        }
                    }
                    Ok(Some(packet)) => {
                        let _ = rec_tx.send(packet.clone());
                        let _ = play_tx.send(packet);
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = video_tx.send(Err(e));
                        break;
                    }
                }
            }
        })
        .context("spawn flat pipe thread")?;
    Ok(PipeChannels { video: video_rx, audio: rec_rx })
}

/// Plays the stream's audio packets until the pipe reader stops.
/// `device`: the speakers to play through (empty = system default).
fn play_audio(packets: Receiver<Packet>, device: &str) {
    let device = (!device.is_empty()).then_some(device);
    // Created lazily on the first audio packet (the agent sends config first).
    let mut audio: Option<crate::audioplay::AacPlayer> = None;
    // Has the current player been given the AAC config yet?
    let mut player_configured = false;
    // The AAC config arrives once, so re-enabling audio later still needs it.
    let mut audio_config: Option<Vec<u8>> = None;
    let mut audio_pkts = 0u64;
    let mut init_failures = 0u32;
    let mut retry_at = Instant::now();
    let mut last_report = Instant::now();

    for (kind, data) in packets {
        if last_report.elapsed() >= Duration::from_secs(10) {
            last_report = Instant::now();
            let (underruns, trims, queued) = crate::audioplay::health();
            flat_log(&format!(
                "audio health: {audio_pkts} packets, {underruns} dropouts, {trims} cuts, {queued} ms queued"
            ));
        }
        if kind == 2 {
            audio_config = Some(data.clone());
        }
        // Always decode, even when muted: the mute only silences the speakers
        // (see `audioplay::set_muted`), so the waveform stays live.
        audio_pkts += 1;
        if audio_pkts == 1 {
            flat_log(&format!("first audio packet from agent (kind={kind}, {} bytes)", data.len()));
        }
        if audio.is_none() {
            if Instant::now() < retry_at {
                continue;
            }
            match crate::audioplay::AacPlayer::new(device) {
                Ok(p) => {
                    flat_log(&format!("audio player created (after {init_failures} failed tries)"));
                    audio = Some(p);
                    player_configured = false;
                    init_failures = 0;
                }
                Err(e) => {
                    if init_failures == 0 {
                        flat_log(&format!("audio init FAILED, will keep retrying: {e:#}"));
                    }
                    init_failures += 1;
                    retry_at = Instant::now() + AUDIO_RETRY;
                    continue;
                }
            }
        }
        if let Some(p) = audio.as_mut() {
            // A player made after the config packet went by still needs it.
            if !player_configured {
                if let Some(asc) = audio_config.as_ref() {
                    if let Err(e) = p.feed(asc, true) {
                        flat_log(&format!("audio config feed error: {e:#}"));
                    }
                    player_configured = true;
                }
            }
            if kind == 1 {
                if let Err(e) = p.feed(&data, false) {
                    flat_log(&format!("audio feed error: {e:#}"));
                }
            }
        }
    }
}

/// Headless: capture the live flat view for `seconds`, save the latest frame to
/// PNG. Proves the whole pipeline (agent -> exec-out -> decode) end to end.
pub fn run_flat_shot(
    serial: &str,
    out: PathBuf,
    seconds: u64,
    w: u32,
    h: u32,
    bitrate: u32,
    fps: u32,
) -> Result<()> {
    push_agent(serial)?;
    // Headless one-shot: video only, no need to capture audio.
    let mut child = spawn_agent(serial, w, h, bitrate, fps, false, true)?;
    drain_stderr(&mut child);
    let stdout = child.stdout.take().context("agent stdout missing")?;
    let mut reader = std::io::BufReader::with_capacity(65536, stdout);

    let (w, h) = read_dims(&mut reader)?;
    eprintln!("[flat] stream {w}x{h}, decoding for {seconds}s…");
    let mut dec = H264Decoder::new(w, h)?;

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut last: Option<Frame> = None;
    let mut count = 0u64;
    while Instant::now() < deadline {
        match read_packet(&mut reader)? {
            Some((0, au)) => {
                for frame in dec.decode(&au)? {
                    last = Some(frame);
                    count += 1;
                }
            }
            Some(_) => {} // headless: ignore audio
            None => break,
        }
    }
    let _ = child.kill();

    let frame = last.ok_or_else(|| anyhow!("no frames decoded"))?;
    let img = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
        .ok_or_else(|| anyhow!("frame buffer size mismatch"))?;
    img.save(&out)?;
    eprintln!("[flat] decoded {count} frames; saved {} ({}x{})", out.display(), frame.width, frame.height);
    Ok(())
}

/// A live flat-view session for the GUI: owns the agent + decode thread and
/// publishes the latest frame into a [`FrameSlot`] (same as the scrcpy path).
/// What a running flat stream was started with, so the GUI can tell when the
/// quality knobs no longer match and offer to re-apply them. Audio is NOT here:
/// it's toggled live (the agent always streams it, the client mutes).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FlatConfig {
    pub max_size: u32,
    pub bitrate: u32,
    pub fps: u32,
    /// False = audio only (the PC as an audio relay): no capture or video.
    pub video: bool,
}

pub struct FlatHandle {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    child: Arc<Mutex<Option<Child>>>,
    pub slot: Arc<Mutex<FrameSlot>>,
    pub status: Arc<Mutex<Status>>,
    pub config: FlatConfig,
    record_tx: Sender<FlatRec>,
    recording: Arc<AtomicBool>,
}

impl FlatHandle {
    /// `audio_output_device` names the speakers to play through (empty =
    /// system default). Mute is global and live: see `audioplay::set_muted`.
    pub fn start(
        serial: String,
        config: FlatConfig,
        audio_output_device: String,
        repaint: egui::Context,
    ) -> Self {
        // A square bounding box: the agent fits the real flat-view aspect in it.
        let FlatConfig { max_size: w, bitrate, fps, video } = config;
        let h = w;
        let stop = Arc::new(AtomicBool::new(false));
        let slot = Arc::new(Mutex::new(FrameSlot::default()));
        let status = Arc::new(Mutex::new(Status::Connecting));
        let child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let recording = Arc::new(AtomicBool::new(false));
        let (record_tx, record_rx) = unbounded();

        let join = {
            let (stop, slot, status, child, serial, recording) = (
                stop.clone(),
                slot.clone(),
                status.clone(),
                child.clone(),
                serial.clone(),
                recording.clone(),
            );
            std::thread::Builder::new()
                .name("flat-stream".into())
                .spawn(move || {
                    // The wireless Quest drops the adb pipe now and then; keep the
                    // view alive by reconnecting. Gentle backoff (2s..10s) so we
                    // never hammer a flaky device with a tight reconnect loop.
                    let base = Duration::from_secs(2);
                    let cap = Duration::from_secs(10);
                    let mut backoff = base;
                    while !stop.load(Ordering::Relaxed) {
                        let started = Instant::now();
                        let result = run_gui(
                            &serial, w, h, bitrate, fps, video, &audio_output_device,
                            &stop, &slot, &status, &child, &recording, &record_rx, &repaint,
                        );
                        // Tear down this attempt's child before retrying.
                        recording.store(false, Ordering::Relaxed);
                        if let Some(c) = child.lock().unwrap().as_mut() {
                            let _ = c.kill();
                        }
                        *child.lock().unwrap() = None;

                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Err(e) = &result {
                            eprintln!("[flat] stream dropped: {e:#}");
                        }
                        // A stream that ran a good while then dropped → reconnect
                        // promptly; repeated quick failures → back off.
                        if started.elapsed() >= Duration::from_secs(8) {
                            backoff = base;
                        }
                        *status.lock().unwrap() = Status::Connecting;
                        repaint.request_repaint();

                        // Wait out the backoff, but wake immediately on stop.
                        let mut waited = Duration::ZERO;
                        while waited < backoff && !stop.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(100));
                            waited += Duration::from_millis(100);
                        }
                        backoff = (backoff * 2).min(cap);

                        // Wireless adb drops the device entirely now and then;
                        // re-attach it (once per retry) so the next try can work.
                        if serial.contains(':') && !stop.load(Ordering::Relaxed) {
                            match adb::connect(&serial) {
                                Ok(msg) => flat_log(&format!("re-attached {serial}: {msg}")),
                                Err(e) => flat_log(&format!("re-attach {serial} failed: {e:#}")),
                            }
                        }
                    }
                    recording.store(false, Ordering::Relaxed);
                    if let Some(c) = child.lock().unwrap().as_mut() {
                        let _ = c.kill();
                    }
                    *status.lock().unwrap() = Status::Stopped;
                })
                .expect("spawn flat thread")
        };

        Self {
            stop,
            join: Some(join),
            child,
            slot,
            status,
            config,
            record_tx,
            recording,
        }
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn is_recording(&self) -> bool {
        self.recording.load(Ordering::Relaxed)
    }

    pub fn start_recording(&self, path: PathBuf) {
        let _ = self.record_tx.send(FlatRec::Start(path));
    }

    pub fn stop_recording(&self) {
        let _ = self.record_tx.send(FlatRec::Stop);
    }

    fn signal_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
    }
}

impl Drop for FlatHandle {
    fn drop(&mut self) {
        self.signal_stop();
        if let Some(j) = self.join.take() {
            std::thread::spawn(move || {
                let _ = j.join();
            });
        }
    }
}

fn run_gui(
    serial: &str,
    w: u32,
    h: u32,
    bitrate: u32,
    fps: u32,
    video: bool,
    audio_output_device: &str,
    stop: &Arc<AtomicBool>,
    slot: &Arc<Mutex<FrameSlot>>,
    status: &Arc<Mutex<Status>>,
    child_slot: &Arc<Mutex<Option<Child>>>,
    recording: &Arc<AtomicBool>,
    record_rx: &Receiver<FlatRec>,
    repaint: &egui::Context,
) -> Result<()> {
    // Ensure no previous agent is still alive (leftover session or a reconnect),
    // then give the headset a moment to release its VirtualDisplay.
    kill_device_agent(serial);
    std::thread::sleep(Duration::from_millis(300));
    push_agent(serial)?;
    // Always ask the agent for audio; muting is decided client-side so the
    // toggle takes effect instantly instead of needing a reconnect.
    let mut child = spawn_agent(serial, w, h, bitrate, fps, true, video)?;
    drain_stderr(&mut child);
    let stdout = child.stdout.take().context("agent stdout missing")?;
    *child_slot.lock().unwrap() = Some(child);
    let mut reader = std::io::BufReader::with_capacity(65536, stdout);

    let (w, h) = read_dims(&mut reader)?;
    flat_log(&format!(
        "stream started {w}x{h}; ffmpeg_for_playback={}",
        crate::ffmpeg::use_for_playback()
    ));
    let mut dec = H264Decoder::new(w, h)?;
    *status.lock().unwrap() = Status::Streaming { width: w, height: h, fps: 0.0, decode_ms: 0.0 };
    repaint.request_repaint();

    let pipe = spawn_pipe_reader(reader, fps, audio_output_device.to_string())?;
    // Recording: the flat frames are already what's on screen, so just re-encode
    // them (RGBA->BGRA) to MP4. Created on the first frame after a Start command.
    let mut clip: Option<ClipEncoder> = None;
    let mut pending_record: Option<PathBuf> = None;
    // The AAC config (sent once at stream start) so a recording started later
    // can still mux audio.
    let mut audio_config: Option<Vec<u8>> = None;
    let mut rec_start = Instant::now();
    let mut frames_since = 0u32;
    let mut last_tick = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        while let Ok(cmd) = record_rx.try_recv() {
            match cmd {
                FlatRec::Start(path) => {
                    if let Some(c) = clip.take() {
                        let _ = c.finalize();
                    }
                    pending_record = Some(path);
                }
                FlatRec::Stop => {
                    pending_record = None;
                    if let Some(c) = clip.take() {
                        match c.finalize() {
                            Ok(()) => eprintln!("[flat] recording saved"),
                            Err(e) => eprintln!("[flat] finalize error: {e:#}"),
                        }
                    }
                    recording.store(false, Ordering::Relaxed);
                }
            }
        }

        // Audio: 1 = AAC frame, 2 = AAC codec config. Playback happens on the
        // audio thread; this loop only muxes it into an active recording.
        // Recordings always get audio, even with the speakers muted.
        while let Ok((kind, data)) = pipe.audio.try_recv() {
            if kind == 2 {
                flat_log(&format!("AAC config received ({} bytes)", data.len()));
                if let Some(enc) = clip.as_mut() {
                    enc.set_audio_config(&data);
                }
                audio_config = Some(data);
            } else if let Some(enc) = clip.as_mut() {
                enc.write_audio(&data);
            }
        }

        // Wake now and then even without video, so record commands and audio
        // muxing aren't held up by a static screen.
        let data = match pipe.video.recv_timeout(Duration::from_millis(100)) {
            Ok(Ok(au)) => au,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break, // pipe closed
            Ok(Err(e)) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                return Err(e);
            }
        };
        // Newer video already waiting: decode this one (later frames need it)
        // but skip converting and showing it. Recordings want every frame.
        let show = clip.is_some() || pending_record.is_some() || pipe.video.is_empty();
        for frame in dec.decode_opt(&data, show)? {
            let (fw, fh) = (frame.width, frame.height);

            // Start a pending recording now that we know the frame size.
            if let Some(path) = pending_record.take() {
                match ClipEncoder::new(&path, fw, fh, fps, bitrate) {
                    Ok(mut c) => {
                        // Carry the AAC config so the recording gets an audio track.
                        if let Some(asc) = audio_config.as_ref() {
                            c.set_audio_config(asc);
                        }
                        clip = Some(c);
                        rec_start = Instant::now();
                        recording.store(true, Ordering::Relaxed);
                        eprintln!("[flat] recording -> {} ({fw}x{fh})", path.display());
                    }
                    Err(e) => eprintln!("[flat] record start failed: {e:#}"),
                }
            }
            if let Some(enc) = clip.as_mut() {
                let bgra = rgba_to_bgra(&frame.rgba);
                if let Err(e) = enc.write_bgra(&bgra, rec_start.elapsed().as_micros() as u64) {
                    eprintln!("[flat] record write error: {e:#}");
                    if let Some(c) = clip.take() {
                        let _ = c.finalize();
                    }
                    recording.store(false, Ordering::Relaxed);
                }
            }

            {
                let mut s = slot.lock().unwrap();
                s.frame = Some(frame);
                s.generation = s.generation.wrapping_add(1);
            }
            frames_since += 1;
            repaint.request_repaint();
            if last_tick.elapsed() >= Duration::from_millis(500) {
                let fps = frames_since as f32 / last_tick.elapsed().as_secs_f32();
                frames_since = 0;
                last_tick = Instant::now();
                *status.lock().unwrap() = Status::Streaming { width: fw, height: fh, fps, decode_ms: 0.0 };
            }
        }
    }
    if let Some(c) = clip.take() {
        let _ = c.finalize();
    }
    recording.store(false, Ordering::Relaxed);
    Ok(())
}
