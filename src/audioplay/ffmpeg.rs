//! AAC -> PCM -> speakers via the `ffmpeg` CLI (cross-platform).
//!
//! scrcpy/the agent stream raw AAC-LC: a CONFIG packet (AudioSpecificConfig)
//! then raw access units. ffmpeg's CLI wants ADTS, so we wrap each access unit
//! in a 7-byte ADTS header (built from the ASC) and pipe it in; ffmpeg decodes
//! and resamples to the output device's rate/channels, which we feed to cpal.

use super::output::Output;
use anyhow::{Result, anyhow};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Stdio};

pub struct FfmpegPlayer {
    output: Output,
    /// Live ffmpeg AAC decoder, (re)spawned on each CONFIG packet.
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    /// ADTS header fields parsed from the AudioSpecificConfig.
    adts: Option<crate::ffmpeg::Adts>,
}

impl FfmpegPlayer {
    /// `device_name`: the output device to play through (`None` = default).
    pub fn new(device_name: Option<&str>) -> Result<Self> {
        Ok(Self { output: Output::open(device_name)?, child: None, stdin: None, adts: None })
    }

    pub fn feed(&mut self, data: &[u8], is_config: bool) -> Result<()> {
        if is_config {
            self.adts = Some(crate::ffmpeg::Adts::from_asc(data));
            self.spawn_decoder()?;
            return Ok(());
        }
        let Some(adts) = self.adts else {
            return Ok(()); // haven't seen the config yet
        };
        let Some(stdin) = self.stdin.as_mut() else {
            return Ok(());
        };
        let header = adts.header(data.len());
        if stdin.write_all(&header).and_then(|_| stdin.write_all(data)).is_err() {
            // ffmpeg died; tear down so the next CONFIG respawns it.
            self.stdin = None;
            if let Some(mut c) = self.child.take() {
                let _ = c.kill();
            }
        }
        Ok(())
    }

    fn spawn_decoder(&mut self) -> Result<()> {
        // Replace any previous decoder process.
        self.stdin = None;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }

        let mut cmd = crate::ffmpeg::command().ok_or_else(|| anyhow!("ffmpeg not available"))?;
        cmd.args(["-f", "aac", "-i", "pipe:0"])
            .args(["-f", "f32le"])
            .args(["-ar", &self.output.rate.to_string()])
            .args(["-ac", &self.output.channels.to_string()])
            .arg("pipe:1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| anyhow!("spawn ffmpeg (audio): {e}"))?;
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().ok_or_else(|| anyhow!("ffmpeg audio stdout"))?;
        crate::ffmpeg::drain_stderr(&mut child, "audio");

        // Reader thread: f32le PCM (already at device rate/channels) -> queue.
        let shared = self.output.buffer.clone();
        std::thread::Builder::new()
            .name("ffmpeg-audio-read".into())
            .spawn(move || {
                let mut acc: Vec<u8> = Vec::new();
                let mut buf = [0u8; 8192];
                loop {
                    match stdout.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            acc.extend_from_slice(&buf[..n]);
                            let usable = acc.len() - (acc.len() % 4);
                            if usable == 0 {
                                continue;
                            }
                            let mut q = shared.lock().unwrap();
                            for ch in acc[..usable].chunks_exact(4) {
                                q.push(f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]));
                            }
                            q.trim();
                            drop(q);
                            acc.drain(..usable);
                        }
                    }
                }
            })
            .ok();

        self.child = Some(child);
        self.stdin = stdin;
        Ok(())
    }
}

impl Drop for FfmpegPlayer {
    fn drop(&mut self) {
        self.stdin = None;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
