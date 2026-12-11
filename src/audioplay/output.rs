//! Speaker output shared by both AAC backends: opens the cpal stream and holds
//! the jitter buffer that sits between decoded audio and the device callback.

use anyhow::{Result, anyhow, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Speaker mute. Muting only silences the device: audio keeps decoding, so the
/// waveform stays live and recordings still get their audio track.
static MUTED: AtomicBool = AtomicBool::new(false);

pub fn set_muted(muted: bool) {
    MUTED.store(muted, Ordering::Relaxed);
}

pub fn is_muted() -> bool {
    MUTED.load(Ordering::Relaxed)
}

/// Playback health, for the log: times the queue ran dry (an audible gap) and
/// times it overflowed and was cut (an audible skip), plus its current depth.
static UNDERRUNS: AtomicU64 = AtomicU64::new(0);
static TRIMS: AtomicU64 = AtomicU64::new(0);
static QUEUED_MS: AtomicU64 = AtomicU64::new(0);

/// `(underruns, trims, queued ms)` since the program started.
pub fn health() -> (u64, u64, u64) {
    (UNDERRUNS.load(Ordering::Relaxed), TRIMS.load(Ordering::Relaxed), QUEUED_MS.load(Ordering::Relaxed))
}

/// Waveform history: one (min, max) peak pair per [`SCOPE_BLOCK_MS`] of audio.
const SCOPE_BLOCK_MS: usize = 5;
/// How much history the waveform keeps.
const SCOPE_WINDOW_MS: usize = 3000;
const SCOPE_BLOCKS: usize = SCOPE_WINDOW_MS / SCOPE_BLOCK_MS;

struct Scope {
    peaks: VecDeque<(f32, f32)>,
    updated: Option<Instant>,
}

static SCOPE: Mutex<Scope> = Mutex::new(Scope { peaks: VecDeque::new(), updated: None });

/// The recent waveform envelope, oldest first, as (min, max) pairs in -1..1.
/// Empty when no audio has arrived for a moment.
pub fn scope_snapshot() -> Vec<(f32, f32)> {
    let mut s = SCOPE.lock().unwrap();
    if s.updated.is_none_or(|t| t.elapsed().as_millis() > 500) {
        s.peaks.clear();
        return Vec::new();
    }
    s.peaks.iter().copied().collect()
}

/// Per-buffer accumulator feeding the global [`SCOPE`] once per batch.
struct ScopeAcc {
    block: usize,
    count: usize,
    min: f32,
    max: f32,
    pending: Vec<(f32, f32)>,
}

impl ScopeAcc {
    fn new(rate: u32, channels: u32) -> Self {
        let block = (rate as usize * channels as usize * SCOPE_BLOCK_MS / 1000).max(1);
        Self { block, count: 0, min: 0.0, max: 0.0, pending: Vec::new() }
    }

    fn push(&mut self, s: f32) {
        self.min = self.min.min(s);
        self.max = self.max.max(s);
        self.count += 1;
        if self.count >= self.block {
            self.pending.push((self.min, self.max));
            self.count = 0;
            self.min = 0.0;
            self.max = 0.0;
        }
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let mut s = SCOPE.lock().unwrap();
        s.peaks.extend(self.pending.drain(..));
        let excess = s.peaks.len().saturating_sub(SCOPE_BLOCKS);
        s.peaks.drain(..excess);
        s.updated = Some(Instant::now());
    }
}

/// Audio held back before playback starts, and again after running dry. Wi-Fi
/// delivers packets in clumps, so this is the gap it can leave without an
/// audible dropout, and also the delay it adds.
/// Sized for smooth sound over a bad link rather than the lowest latency.
const PREBUFFER_MS: usize = 150;
/// Ceiling on queued audio, to bound A/V latency if decode outruns playback.
const MAX_BUFFER_MS: usize = 400;
/// Largest playback speed change used to hold the queue at its target: 0.5%,
/// below what an ear notices, and far more than any two clocks disagree by.
const MAX_DRIFT: f64 = 0.005;

/// Interleaved f32 samples waiting for the device callback.
pub struct JitterBuffer {
    samples: VecDeque<f32>,
    playing: bool,
    channels: usize,
    prebuffer: usize,
    max: usize,
    scope: ScopeAcc,
    /// Smoothed queue length, for [`drift_correction`](Self::drift_correction).
    fill_avg: f64,
}

impl JitterBuffer {
    fn new(rate: u32, channels: u32) -> Self {
        let per_ms = rate as usize * channels as usize / 1000;
        Self {
            samples: VecDeque::new(),
            playing: false,
            channels: (channels as usize).max(1),
            prebuffer: per_ms * PREBUFFER_MS,
            max: per_ms * MAX_BUFFER_MS,
            scope: ScopeAcc::new(rate, channels),
            fill_avg: 0.0,
        }
    }

    /// Factor to scale the resampling step by, before pushing a decoded batch.
    ///
    /// The headset's audio clock and this PC's sound card never run at exactly
    /// the same rate. Uncorrected, the queue slowly fills until [`trim`](Self::trim)
    /// cuts audio out, or slowly empties until playback runs dry and stops to
    /// rebuild its cushion: regular skips or gaps. Holding the average queue at
    /// the prebuffer level by consuming input slightly faster or slower avoids both.
    pub fn drift_correction(&mut self) -> f64 {
        if !self.playing {
            self.fill_avg = 0.0;
            return 1.0;
        }
        let len = self.samples.len() as f64;
        // About one second of decoded batches to settle; Wi-Fi clumps average out.
        self.fill_avg = if self.fill_avg == 0.0 { len } else { self.fill_avg + (len - self.fill_avg) * 0.02 };
        let target = self.prebuffer.max(1) as f64;
        let error = (self.fill_avg - target) / target;
        1.0 + (error * 0.01).clamp(-MAX_DRIFT, MAX_DRIFT)
    }

    pub fn push(&mut self, sample: f32) {
        self.scope.push(sample);
        self.samples.push_back(sample);
    }

    /// Call after pushing a batch. Over the ceiling, drop the oldest audio back
    /// to the prebuffer level: one small skip, with a cushion left to play.
    pub fn trim(&mut self) {
        self.scope.flush();
        if self.samples.len() > self.max {
            let excess = self.samples.len() - self.prebuffer;
            self.samples.drain(..excess - excess % self.channels);
            TRIMS.fetch_add(1, Ordering::Relaxed);
        }
        let per_ms = (self.prebuffer / PREBUFFER_MS).max(1);
        QUEUED_MS.store((self.samples.len() / per_ms) as u64, Ordering::Relaxed);
    }

    /// Fill one device buffer. Whole frames only, so a partly delivered frame
    /// can't leave the left and right channels swapped afterwards.
    fn fill(&mut self, out: &mut [f32]) {
        if !self.playing && self.samples.len() >= self.prebuffer {
            self.playing = true;
        }
        // Muted: keep consuming at the device's pace, but output silence.
        let gain = if is_muted() { 0.0 } else { 1.0 };
        for frame in out.chunks_mut(self.channels) {
            if self.playing && self.samples.len() < frame.len() {
                self.playing = false; // ran dry: rebuild the cushion before resuming
                UNDERRUNS.fetch_add(1, Ordering::Relaxed);
            }
            for sample in frame.iter_mut() {
                *sample = if self.playing { self.samples.pop_front().unwrap_or(0.0) * gain } else { 0.0 };
            }
        }
    }
}

/// An open output stream. Dropping it stops playback.
pub struct Output {
    pub buffer: Arc<Mutex<JitterBuffer>>,
    pub rate: u32,
    pub channels: u32,
    _stream: cpal::Stream,
}

impl Output {
    /// Open the default output device.
    ///
    /// cpal activates the default device on a Windows thread-pool thread so the
    /// stream can follow default-device changes. That fails with "Cannot change
    /// thread mode" while pool threads are in the wrong COM apartment, which can
    /// last for many seconds. Opening the same device directly activates it on
    /// this thread and isn't affected, at the cost of not following a later
    /// default-device change.
    ///
    /// `device_name` picks a named output device instead; if it's gone (say, an
    /// uninstalled virtual cable) the default is used.
    pub fn open(device_name: Option<&str>) -> Result<Self> {
        let host = cpal::default_host();
        let device = super::resolve_output_device(device_name)?;
        let error = match Self::open_device(&device) {
            Ok(output) => return Ok(output),
            Err(e) => e,
        };
        eprintln!("[audio] output device failed, opening it directly: {error:#}");

        let id = device.id().map_err(|e| anyhow!("default device id: {e}"))?;
        let direct = host
            .output_devices()
            .map_err(|e| anyhow!("list output devices: {e}"))?
            .find(|d| d.id().is_ok_and(|other| other == id))
            .ok_or(error)?;
        Self::open_device(&direct)
    }

    fn open_device(device: &cpal::Device) -> Result<Self> {
        let supported = device
            .default_output_config()
            .map_err(|e| anyhow!("default output config: {e}"))?;
        let rate = supported.sample_rate();
        let channels = supported.channels() as u32;
        let sample_format = supported.sample_format();
        let config: cpal::StreamConfig = supported.config();

        let buffer = Arc::new(Mutex::new(JitterBuffer::new(rate, channels)));
        let cb_buf = buffer.clone();
        let err_fn = |e| eprintln!("[audio] stream error: {e}");

        // We only ever queue f32; convert in the callback for i16/u16 devices.
        let stream = match sample_format {
            cpal::SampleFormat::F32 => device.build_output_stream(
                config.clone(),
                move |data: &mut [f32], _| cb_buf.lock().unwrap().fill(data),
                err_fn,
                None,
            ),
            cpal::SampleFormat::I16 => device.build_output_stream(
                config.clone(),
                move |data: &mut [i16], _| {
                    let mut tmp = vec![0f32; data.len()];
                    cb_buf.lock().unwrap().fill(&mut tmp);
                    for (o, s) in data.iter_mut().zip(tmp) {
                        *o = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                    }
                },
                err_fn,
                None,
            ),
            cpal::SampleFormat::U16 => device.build_output_stream(
                config.clone(),
                move |data: &mut [u16], _| {
                    let mut tmp = vec![0f32; data.len()];
                    cb_buf.lock().unwrap().fill(&mut tmp);
                    for (o, s) in data.iter_mut().zip(tmp) {
                        let v = (s.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32;
                        *o = v as u16;
                    }
                },
                err_fn,
                None,
            ),
            other => bail!("unsupported output sample format: {other:?}"),
        }
        .map_err(|e| anyhow!("build output stream: {e}"))?;

        stream.play().map_err(|e| anyhow!("stream.play: {e}"))?;
        eprintln!("[audio] output {rate} Hz x{channels} ({sample_format:?})");

        Ok(Self { buffer, rate, channels, _stream: stream })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 kHz stereo keeps the numbers readable: 2 samples per ms.
    fn buffer() -> JitterBuffer {
        JitterBuffer::new(1000, 2)
    }

    fn push_n(b: &mut JitterBuffer, n: usize) {
        for i in 0..n {
            b.push(i as f32 + 1.0);
        }
    }

    /// Prebuffer and ceiling in samples at 1 kHz stereo.
    const P: usize = PREBUFFER_MS * 2;
    const M: usize = MAX_BUFFER_MS * 2;

    #[test]
    fn stays_silent_until_prebuffered() {
        let mut b = buffer();
        push_n(&mut b, P - 1);
        let mut out = [1.0f32; 4];
        b.fill(&mut out);
        assert_eq!(out, [0.0; 4]);
        assert_eq!(b.samples.len(), P - 1);

        b.push(P as f32);
        b.fill(&mut out);
        assert_eq!(out, [1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn running_dry_rebuilds_the_cushion() {
        let mut b = buffer();
        push_n(&mut b, P);
        let mut out = vec![0f32; P + 2];
        b.fill(&mut out);
        assert_eq!(out[P - 1], P as f32);
        assert_eq!(&out[P..], &[0.0, 0.0]);

        // A little new audio isn't enough to resume yet.
        push_n(&mut b, 10);
        let mut next = [1.0f32; 4];
        b.fill(&mut next);
        assert_eq!(next, [0.0; 4]);
        assert_eq!(b.samples.len(), 10);
    }

    #[test]
    fn overflow_keeps_the_newest_audio() {
        let mut b = buffer();
        push_n(&mut b, M + 2);
        b.trim();
        assert_eq!(b.samples.len(), P);
        assert_eq!(b.samples.back(), Some(&((M + 2) as f32)));
        assert_eq!(b.samples.front(), Some(&((M + 3 - P) as f32)));
    }

    #[test]
    fn at_the_ceiling_nothing_is_dropped() {
        let mut b = buffer();
        push_n(&mut b, M);
        b.trim();
        assert_eq!(b.samples.len(), M);
    }

    #[test]
    fn drift_correction_pulls_the_queue_toward_its_target() {
        let mut b = buffer();
        push_n(&mut b, P);
        assert_eq!(b.drift_correction(), 1.0, "no correction before playback starts");
        let mut out = [0f32; 2];
        b.fill(&mut out); // starts playing, just under target
        assert!((b.drift_correction() - 1.0).abs() < 0.001);

        push_n(&mut b, P); // well over target: consume input faster
        for _ in 0..200 {
            b.drift_correction();
        }
        let fast = b.drift_correction();
        assert!(fast > 1.0 && fast <= 1.0 + MAX_DRIFT);

        b.samples.truncate(20); // well under target: consume input slower
        for _ in 0..400 {
            b.drift_correction();
        }
        assert!(b.drift_correction() < 1.0);
    }

    #[test]
    fn partial_frame_waits_instead_of_swapping_channels() {
        let mut b = buffer();
        push_n(&mut b, P + 1); // whole frames plus a lone left sample
        let mut out = vec![0f32; P + 2];
        b.fill(&mut out);
        assert_eq!(&out[P..], &[0.0, 0.0]);
        assert_eq!(b.samples.len(), 1);
        assert_eq!(b.samples.front(), Some(&((P + 1) as f32)));
    }
}
