//! AAC -> PCM -> speakers via the built-in Media Foundation AAC decoder
//! (Windows fallback when ffmpeg is absent).
//!
//! scrcpy streams raw AAC-LC (a CONFIG packet carrying the AudioSpecificConfig,
//! then raw access units). We decode with the MF AAC decoder and play through
//! cpal, resampling to the output device's rate as needed.

use super::output::{JitterBuffer, Output};
use anyhow::{Result, anyhow};
use std::mem::ManuallyDrop;

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::GUID;

const MF_VERSION_VAL: u32 = 0x0002_0070;
/// CLSID_CMSAACDecMFT — Microsoft AAC Audio Decoder.
const CLSID_AAC_DECODER: GUID = GUID::from_u128(0x32D186A7_218F_4C75_8876_DD77273A8999);

pub struct MfPlayer {
    output: Output,
    decoder: Option<AacDecoder>,
    // Linear-resampler state (decoder rate -> output rate), canonical stereo.
    resamp_pos: f64,
    prev: [f32; 2],
}

impl MfPlayer {
    /// `device_name`: the output device to play through (`None` = default).
    pub fn new(device_name: Option<&str>) -> Result<Self> {
        // Same apartment as the decoder below, whichever thread we're created on.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let output = Output::open(device_name)?;
        Ok(Self { output, decoder: None, resamp_pos: 0.0, prev: [0.0; 2] })
    }

    pub fn feed(&mut self, data: &[u8], is_config: bool) -> Result<()> {
        if is_config {
            // CONFIG packet = AudioSpecificConfig; (re)build the decoder.
            self.decoder = Some(AacDecoder::new(data)?);
            return Ok(());
        }
        let Some(decoder) = self.decoder.as_mut() else {
            return Ok(()); // haven't seen the config yet
        };
        let (pcm, dec_rate, dec_ch) = decoder.decode(data)?;
        if pcm.is_empty() {
            return Ok(());
        }
        self.enqueue(&pcm, dec_rate, dec_ch);
        Ok(())
    }

    /// Resample decoded i16 frames into the shared f32 queue at the device rate.
    fn enqueue(&mut self, pcm: &[i16], dec_rate: u32, dec_ch: u32) {
        let dec_ch = dec_ch.max(1) as usize;
        let frames = pcm.len() / dec_ch;
        if frames == 0 {
            return;
        }
        // Canonical stereo source frame fetch.
        let src = |i: usize| -> [f32; 2] {
            let base = i * dec_ch;
            let l = pcm[base] as f32 / 32768.0;
            let r = if dec_ch >= 2 { pcm[base + 1] as f32 / 32768.0 } else { l };
            [l, r]
        };

        let channels = self.output.channels;
        let mut out = self.output.buffer.lock().unwrap();
        // Source frames per output frame, nudged to track the two clocks' drift.
        let ratio = dec_rate as f64 / self.output.rate as f64 * out.drift_correction();

        let mut pos = self.resamp_pos;
        while pos < frames as f64 {
            let idx = pos.floor() as usize;
            let frac = (pos - idx as f64) as f32;
            let a = if idx == 0 { self.prev } else { src(idx - 1) };
            let b = src(idx.min(frames - 1));
            let l = a[0] + (b[0] - a[0]) * frac;
            let r = a[1] + (b[1] - a[1]) * frac;
            push_frame(&mut out, l, r, channels);
            pos += ratio;
        }
        out.trim();
        // Carry fractional position into the next buffer.
        self.resamp_pos = pos - frames as f64;
        self.prev = src(frames - 1);
    }
}

fn push_frame(out: &mut JitterBuffer, l: f32, r: f32, channels: u32) {
    match channels {
        1 => out.push((l + r) * 0.5),
        2 => {
            out.push(l);
            out.push(r);
        }
        n => {
            out.push(l);
            out.push(r);
            for _ in 2..n {
                out.push(0.0);
            }
        }
    }
}

/// Parse sample rate + channel count out of an AudioSpecificConfig.
fn parse_asc(asc: &[u8]) -> (u32, u32) {
    if asc.len() < 2 {
        return (48_000, 2);
    }
    let freq_idx = ((asc[0] & 0x07) << 1) | (asc[1] >> 7);
    let chan = (asc[1] >> 3) & 0x0F;
    const RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ];
    let sr = RATES.get(freq_idx as usize).copied().unwrap_or(48_000);
    (sr, (chan as u32).clamp(1, 8))
}

struct AacDecoder {
    transform: IMFTransform,
    out_sample: Option<IMFSample>,
    sample_rate: u32,
    channels: u32,
    pts: i64,
}

impl AacDecoder {
    fn new(asc: &[u8]) -> Result<Self> {
        let (sample_rate, channels) = parse_asc(asc);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION_VAL, MFSTARTUP_NOSOCKET)
                .map_err(|e| anyhow!("MFStartup(audio): {e}"))?;

            let transform: IMFTransform =
                CoCreateInstance(&CLSID_AAC_DECODER, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| anyhow!("create AAC decoder MFT: {e}"))?;

            // Input: raw AAC with the ASC supplied as user data (12-byte
            // HEAACWAVEINFO tail + AudioSpecificConfig).
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
            input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            input.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            let mut user_data = vec![0u8; 12];
            user_data[2] = 0xFE; // wAudioProfileLevelIndication = unknown
            user_data.extend_from_slice(asc);
            input.SetBlob(&MF_MT_USER_DATA, &user_data)?;
            transform.SetInputType(0, &input, 0)?;

            // Output: 16-bit interleaved PCM.
            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
            output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            output.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, channels * 2)?;
            output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, sample_rate * channels * 2)?;
            transform.SetOutputType(0, &output, 0)?;

            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            eprintln!("[audio] AAC {sample_rate} Hz x{channels}");
            Ok(Self { transform, out_sample: None, sample_rate, channels, pts: 0 })
        }
    }

    fn decode(&mut self, au: &[u8]) -> Result<(Vec<i16>, u32, u32)> {
        let mut pcm = Vec::new();
        unsafe {
            let sample = self.make_input_sample(au)?;
            loop {
                match self.transform.ProcessInput(0, &sample, 0) {
                    Ok(()) => break,
                    Err(e) if e.code() == MF_E_NOTACCEPTING => self.drain(&mut pcm)?,
                    Err(e) => return Err(anyhow!("AAC ProcessInput: {e}")),
                }
            }
            self.drain(&mut pcm)?;
        }
        Ok((pcm, self.sample_rate, self.channels))
    }

    unsafe fn make_input_sample(&mut self, au: &[u8]) -> Result<IMFSample> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(au.len() as u32)?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(au.as_ptr(), ptr, au.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(au.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.pts)?;
            self.pts += 213_333; // ~1024 samples @ 48k in 100ns units
            Ok(sample)
        }
    }

    unsafe fn drain(&mut self, pcm: &mut Vec<i16>) -> Result<()> {
        loop {
            self.ensure_out_sample()?;
            if let Some(s) = &self.out_sample {
                if let Ok(buf) = unsafe { s.GetBufferByIndex(0) } {
                    let _ = unsafe { buf.SetCurrentLength(0) };
                }
            }
            let mut out = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(self.out_sample.clone()),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let res = unsafe { self.transform.ProcessOutput(0, &mut out, &mut status) };
            unsafe { ManuallyDrop::drop(&mut out[0].pSample) };

            match res {
                Ok(()) => self.read_pcm(pcm)?,
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // Re-fetch the negotiated output type and retry.
                    self.out_sample = None;
                }
                Err(e) => return Err(anyhow!("AAC ProcessOutput: {e}")),
            }
        }
        Ok(())
    }

    fn ensure_out_sample(&mut self) -> Result<()> {
        if self.out_sample.is_some() {
            return Ok(());
        }
        unsafe {
            let info = self.transform.GetOutputStreamInfo(0)?;
            let size = info.cbSize.max(self.sample_rate * self.channels * 2 / 8).max(8192);
            let buffer = MFCreateMemoryBuffer(size)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            self.out_sample = Some(sample);
        }
        Ok(())
    }

    fn read_pcm(&mut self, pcm: &mut Vec<i16>) -> Result<()> {
        let Some(sample) = &self.out_sample else { return Ok(()) };
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let bytes = std::slice::from_raw_parts(ptr, len as usize);
            for ch in bytes.chunks_exact(2) {
                pcm.push(i16::from_le_bytes([ch[0], ch[1]]));
            }
            buffer.Unlock()?;
        }
        Ok(())
    }
}

impl Drop for AacDecoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::time::Duration;
    use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;
    use windows::Win32::System::Threading::{PTP_CALLBACK_INSTANCE, TrySubmitThreadpoolCallback};

    unsafe extern "system" fn leave_thread_in_sta(_: PTP_CALLBACK_INSTANCE, _: *mut c_void) {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        std::thread::sleep(Duration::from_millis(300)); // keep this thread busy so others spawn
    }

    /// Needs a real audio device, so run it with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn opens_while_pool_threads_are_in_the_wrong_apartment() {
        for _ in 0..64 {
            let _ = unsafe { TrySubmitThreadpoolCallback(Some(leave_thread_in_sta), None, None) };
        }
        std::thread::sleep(Duration::from_millis(1500));
        MfPlayer::new(None).expect("audio output should open despite the pool state");
    }
}
