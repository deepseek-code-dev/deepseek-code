//! Local Qwen3-TTS. The downloader never receives the text being spoken.
//!
//! In `auto` mode the server's time zone (TZ or system setting) selects the first
//! download source: ModelScope for mainland China, Hugging Face otherwise. If a
//! download fails, the other source is tried. Set `DEEPSEEK_CODE_TTS_SOURCE` to
//! `modelscope` or `huggingface` to use only that source, e.g. in a UTC container.

#[cfg(target_os = "linux")]
mod linux;
mod model;

use anyhow::{ensure, Context, Result};
#[cfg(target_os = "linux")]
use linux::Model;
use std::{io::Cursor, path::PathBuf, sync::Arc};
use talechime_qwen3_tts::{auto_device, Language, SynthesisOptions};
#[cfg(not(target_os = "linux"))]
use talechime_qwen3_tts::{Qwen3TTS as Model, Speaker};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// Clones share model weights and serialize requests to limit peak memory.
#[derive(Clone)]
pub struct Tts {
    cache: PathBuf,
    model: Arc<Mutex<Option<Model>>>,
}

impl Tts {
    /// Does not touch disk, initialize a device or contact a model host.
    pub fn new(cache: PathBuf) -> Self {
        Self {
            cache,
            model: Arc::default(),
        }
    }

    /// Return a complete 24 kHz mono PCM WAV. Dropping the future cancels work.
    pub async fn synthesize(&self, input: &str) -> Result<Vec<u8>> {
        let text = input.trim().to_owned();
        ensure!(!text.is_empty(), "input is required");
        let mut model = self.model.clone().lock_owned().await;
        let cache = self.cache.clone();
        let cancel = CancellationToken::new();
        let _guard = cancel.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            if model.is_none() {
                let dir = model::prepare(&cache, &cancel)?;
                let path = dir.to_str().context("invalid TTS cache path")?;
                *model = Some(Model::from_pretrained(path, auto_device()?)?);
            }
            ensure!(!cancel.is_cancelled(), "synthesis cancelled");
            let model = model.as_mut().unwrap();
            let language = language(&text);
            let options = SynthesisOptions {
                chunk_frames: 50,
                ..Default::default()
            };
            #[cfg(target_os = "linux")]
            let samples = model.synthesize(text, language, options, &cancel)?;
            #[cfg(not(target_os = "linux"))]
            let samples = {
                let mut session =
                    model.synthesize_streaming(&text, Speaker::Serena, language, options)?;
                let mut samples = Vec::new();
                while let Some(chunk) = session.next_chunk_with_cancel(|| cancel.is_cancelled())? {
                    samples.extend(chunk.samples);
                }
                samples
            };
            ensure!(!cancel.is_cancelled(), "synthesis cancelled");
            wav(&samples)
        })
        .await?
    }
}

fn language(input: &str) -> Language {
    if input.contains(|c| matches!(c, '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{323af}')) {
        Language::Chinese
    } else {
        Language::English
    }
}

fn wav(samples: &[f32]) -> Result<Vec<u8>> {
    ensure!(!samples.is_empty(), "TTS returned no audio");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 24_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut data = Cursor::new(Vec::with_capacity(44 + samples.len() * 2));
    let mut writer = hound::WavWriter::new(&mut data, spec)?;
    for sample in samples {
        writer.write_sample((sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
    }
    writer.finalize()?;
    Ok(data.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_lessons_may_include_english_terms() {
        assert_eq!(language("Rust 的所有权"), Language::Chinese);
        assert_eq!(language("Let's learn Rust."), Language::English);
    }

    #[test]
    fn wav_is_playable_mono_pcm_and_clips_outliers() {
        let bytes = wav(&[-1.5, 0.0, 1.5]).unwrap();
        let mut reader = hound::WavReader::new(Cursor::new(bytes)).unwrap();
        assert_eq!(reader.spec().sample_rate, 24_000);
        assert_eq!(reader.spec().channels, 1);
        assert_eq!(reader.spec().bits_per_sample, 16);
        let samples: Vec<i16> = reader.samples().map(Result::unwrap).collect();
        assert_eq!(samples, [-32767, 0, 32767]);
        assert!(wav(&[]).is_err());
    }

    #[tokio::test]
    async fn construction_and_cancelled_waiters_do_not_start_downloads() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join("tts");
        let tts = Tts::new(cache.clone());
        assert!(tts.synthesize("  ").await.is_err());
        let _busy = tts.model.lock().await;
        let other = tts.clone();
        let task = tokio::spawn(async move { other.synthesize("Hello").await });
        tokio::task::yield_now().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!cache.exists());
    }
}
