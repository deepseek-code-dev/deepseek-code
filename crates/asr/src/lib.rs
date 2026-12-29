//! Offline multilingual Whisper. Only explicit setup can access the network.
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext};

pub const MODEL: &str = "ggml-small-q5_1.bin";
const URL: &str = "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin";
const SIZE: u64 = 190_085_487;
const SHA256: &str = "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb";
const RATE: usize = 16_000;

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

fn verified_model(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(SIZE + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == SIZE && format!("{:x}", Sha256::digest(&bytes)) == SHA256,
        "Local voice model failed verification"
    );
    Ok(bytes)
}

/// Download only when the pinned model is missing or fails verification.
pub async fn install(dir: &Path) -> Result<()> {
    let path = dir.join(MODEL);
    let check = path.clone();
    if tokio::task::spawn_blocking(move || verified_model(&check).is_ok()).await? {
        return Ok(());
    }
    tokio::fs::create_dir_all(dir).await?;
    let (file, temp) = tempfile::NamedTempFile::new_in(dir)?.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut response = reqwest::Client::builder()
        .https_only(true)
        .timeout(std::time::Duration::from_secs(600))
        .build()?
        .get(URL)
        .send()
        .await
        .map_err(|e| e.without_url())?
        .error_for_status()
        .map_err(|e| e.without_url())?;
    let mut total = 0;
    while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url())? {
        total += chunk.len() as u64;
        ensure!(total <= SIZE, "Speech model download too large");
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    drop(file);
    tokio::task::spawn_blocking(move || -> Result<()> {
        verified_model(&temp)?;
        temp.persist(path)?;
        Ok(())
    })
    .await?
}

fn samples(wav: &[u8]) -> Result<Vec<f32>> {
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
    Ok((0..length)
        .map(|i| {
            let pos = i as f64 * rate as f64 / RATE as f64;
            let a = pos as usize;
            let b = (a + 1).min(mono.len() - 1);
            mono[a] + (mono[b] - mono[a]) * pos.fract() as f32
        })
        .collect())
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

/// Transcribe a 16-bit PCM WAV without network access. Drop the future to cancel.
pub async fn recognize(dir: &Path, wav: Vec<u8>, language: Option<&str>) -> Result<Transcript> {
    let language = match language {
        None | Some("auto") => "auto",
        Some("zh") => "zh",
        Some("en") => "en",
        _ => anyhow::bail!("Local voice language must be auto, zh or en"),
    };
    static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let permit = SLOT.acquire().await?;
    let cancel = CancelOnDrop(Arc::default());
    let flag = cancel.0.clone();
    let path = dir.join(MODEL);
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let audio = samples(&wav)?;
        let model = verified_model(&path)
            .context("Missing or invalid local model; install the voice model again")?;
        whisper_rs::install_logging_hooks();
        let ctx = WhisperContext::new_from_buffer_with_params(&model, Default::default())?;
        drop(model);
        let mut state = ctx.create_state()?;
        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        params.set_language(Some(language));
        params.set_n_threads(
            std::thread::available_parallelism().map_or(1, |n| n.get().min(4)) as i32,
        );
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
        assert_eq!(samples(&encode(16384i16)).unwrap(), vec![0.25; 1600]);
        assert!(samples(&encode(0)).is_err());
        assert!(samples(b"not audio").is_err());
    }

    #[test]
    fn rejects_truncated_model_before_inference() {
        assert!(verified_model(tempfile::NamedTempFile::new().unwrap().path()).is_err());
    }

    #[test]
    fn dropping_request_signals_whisper_to_abort() {
        let guard = CancelOnDrop(Arc::default());
        let flag = guard.0.clone();
        drop(guard);
        assert!(flag.load(Ordering::Relaxed));
    }
}
