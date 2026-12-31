//! Offline speech recognition. Only explicit setup can access the network.
mod tiny;
mod weights;

use anyhow::{ensure, Result};
use serde::Deserialize;
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
pub use tiny::{StreamEvent, TinyAsr, TinySession};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext};

pub const MODEL: &str = "ggml-small-q5_1.bin";
pub const TINYASR: &str = "tinyasr";
const RATE: usize = 16_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Whisper,
    TinyAsr,
}

impl Engine {
    pub fn from_model(model: &str) -> Result<Self> {
        match model {
            MODEL => Ok(Self::Whisper),
            TINYASR => Ok(Self::TinyAsr),
            _ => anyhow::bail!("Unsupported local speech model"),
        }
    }
}

fn language(code: Option<&str>) -> Result<&'static str> {
    match code {
        None | Some("auto") => Ok("auto"),
        Some("zh") => Ok("zh"),
        Some("en") => Ok("en"),
        _ => anyhow::bail!("Local voice language must be auto, zh or en"),
    }
}

fn check_cancel(flag: &AtomicBool) -> Result<()> {
    ensure!(!flag.load(Ordering::Relaxed), "Transcription was cancelled");
    Ok(())
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(4))
}

#[derive(Debug, Deserialize)]
pub struct Segment {
    /// Times in seconds relative to the start of the recording.
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Deserialize)]
pub struct Transcript {
    pub text: String,
    #[serde(default)]
    pub segments: Vec<Segment>,
}

/// Backwards-compatible Whisper setup.
pub async fn install(dir: &Path) -> Result<()> {
    Engine::Whisper.install(dir).await
}

fn samples(wav: &[u8], flag: &AtomicBool) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::new(Cursor::new(wav))?;
    let spec = reader.spec();
    let channels = spec.channels as usize;
    let rate = spec.sample_rate as usize;
    ensure!(
        (1..=32).contains(&channels)
            && (8000..=192000).contains(&rate)
            && spec.bits_per_sample == 16
            && spec.sample_format == hound::SampleFormat::Int,
        "Expected 16-bit PCM WAV at 8–192 kHz"
    );
    let mut mono = Vec::new();
    let mut sum = 0i32;
    for (i, sample) in reader.samples::<i16>().enumerate() {
        if i % 16384 == 0 {
            check_cancel(flag)?;
        }
        sum += i32::from(sample?);
        if (i + 1) % channels == 0 {
            mono.push(sum as f32 / (32768.0 * channels as f32));
            sum = 0;
        }
    }
    ensure!(
        mono.len() >= rate / 10 && mono.iter().any(|v| v.abs() > 0.001),
        "No speech was recognized"
    );
    if rate == RATE {
        return Ok(mono);
    }
    let length = mono.len() as u64 * RATE as u64 / rate as u64;
    (0..length)
        .map(|i| {
            if i % 16384 == 0 {
                check_cancel(flag)?;
            }
            let pos = i as f64 * rate as f64 / RATE as f64;
            let a = pos as usize;
            let b = (a + 1).min(mono.len() - 1);
            Ok(mono[a] + (mono[b] - mono[a]) * pos.fract() as f32)
        })
        .collect()
}

struct CancelOnDrop(Arc<AtomicBool>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

unsafe extern "C" fn cancelled(data: *mut std::ffi::c_void) -> bool {
    // SAFETY: recognize keeps the Arc alive for the synchronous full() call.
    unsafe { &*data.cast::<AtomicBool>() }.load(Ordering::Relaxed)
}

/// Backwards-compatible Whisper transcription.
pub async fn recognize(dir: &Path, wav: Vec<u8>, language: Option<&str>) -> Result<Transcript> {
    Engine::Whisper.recognize(dir, wav, language).await
}

impl Engine {
    /// Transcribe a 16-bit PCM WAV without network access. Drop the future to cancel.
    pub async fn recognize(
        self,
        dir: &Path,
        wav: Vec<u8>,
        lang: Option<&str>,
    ) -> Result<Transcript> {
        let language = language(lang)?;
        static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let permit = SLOT.acquire().await?;
        let cancel = CancelOnDrop(Arc::default());
        let flag = cancel.0.clone();
        let dir = dir.to_owned();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let audio = samples(&wav, &flag)?;
            drop(wav);
            check_cancel(&flag)?;
            if self == Engine::TinyAsr {
                return tiny::transcribe(&dir, &audio, language, &flag);
            }
            let model = weights::WHISPER.load(&dir, &flag)?;
            whisper_rs::install_logging_hooks();
            let ctx = WhisperContext::new_from_buffer_with_params(&model, Default::default())?;
            drop(model);
            check_cancel(&flag)?;
            let mut state = ctx.create_state()?;
            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            params.set_language(Some(language));
            params.set_n_threads(threads() as i32);
            params.set_translate(false);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            params.set_print_timestamps(false);
            params.set_print_special(false);
            params.set_suppress_nst(true);
            // SAFETY: the callback only reads this atomic; flag outlives full().
            unsafe {
                params.set_abort_callback(Some(cancelled));
                params.set_abort_callback_user_data(Arc::as_ptr(&flag).cast_mut().cast());
            }
            state.full(params, &audio)?;
            let mut segments = Vec::new();
            let mut text = String::new();
            for segment in state.as_iter() {
                let part = segment.to_str_lossy()?.into_owned();
                text.push_str(&part);
                segments.push(Segment {
                    start: segment.start_timestamp() as f64 / 100.0,
                    end: segment.end_timestamp() as f64 / 100.0,
                    text: part,
                });
            }
            ensure!(!text.trim().is_empty(), "No speech was recognized");
            Ok(Transcript {
                text: text.trim().to_owned(),
                segments,
            })
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmixes_and_resamples_microphone_pcm_and_rejects_silence() {
        let encode = |value| {
            let mut out = Cursor::new(Vec::new());
            let mut wav = hound::WavWriter::new(
                &mut out,
                hound::WavSpec {
                    channels: 2,
                    sample_rate: 48000,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for _ in 0..4800 {
                wav.write_sample(value).unwrap();
                wav.write_sample(0i16).unwrap();
            }
            wav.finalize().unwrap();
            out.into_inner()
        };
        let flag = AtomicBool::new(false);
        assert_eq!(samples(&encode(16384i16), &flag).unwrap(), vec![0.25; 1600]);
        assert!(samples(&encode(0), &flag).is_err());
        assert!(samples(b"not audio", &flag).is_err());
        flag.store(true, Ordering::Relaxed);
        assert!(samples(&encode(16384i16), &flag).is_err());
    }

    #[test]
    fn rejects_truncated_model_before_inference() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MODEL), b"broken").unwrap();
        assert!(weights::WHISPER
            .load(dir.path(), &AtomicBool::new(false))
            .is_err());
    }

    #[test]
    fn dropping_request_signals_whisper_to_abort() {
        let guard = CancelOnDrop(Arc::default());
        let flag = guard.0.clone();
        drop(guard);
        assert!(flag.load(Ordering::Relaxed));
    }
}
