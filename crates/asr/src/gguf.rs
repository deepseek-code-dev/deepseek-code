//! Whisper and Qwen3-ASR, both run by transcribe.cpp.
use crate::weights::{Asset, QWEN, WHISPER};
use crate::{Segment, Transcript, RATE};
use anyhow::Result;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, Once};
use transcribe_cpp::{
    Backend, CancelToken, Error, Model, ModelOptions, RunOptions, Session, SessionOptions,
    TimestampKind,
};

/// Decoding a turn is a short burst, so use more cores than the live decoder.
fn threads() -> i32 {
    std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2).min(8)) as i32
}

pub(crate) fn open(asset: Asset, dir: &Path, cancel: &AtomicBool) -> Result<Session> {
    static QUIET: Once = Once::new();
    QUIET.call_once(transcribe_cpp::disable_logging);
    let path = asset.verify(dir, cancel)?;
    let options = ModelOptions {
        backend: Backend::Cpu,
        ..Default::default()
    };
    Ok(Model::load_with(path, &options)?.session_with(&SessionOptions {
        n_threads: threads(),
        ..Default::default()
    })?)
}

pub(crate) fn run(session: &mut Session, audio: &[f32], lang: &str) -> Result<Transcript> {
    let options = RunOptions {
        language: (lang != "auto").then(|| lang.to_owned()),
        timestamps: TimestampKind::Auto,
        ..Default::default()
    };
    let result = match session.run(audio, &options) {
        // Keep the words before the model started to repeat itself.
        Err(
            Error::OutputRepetition {
                partial: Some(partial),
                ..
            }
            | Error::OutputTruncated {
                partial: Some(partial),
                ..
            },
        ) => *partial,
        result => result?,
    };
    Ok(Transcript {
        text: result.text.trim().to_owned(),
        segments: result
            .segments
            .into_iter()
            .map(|s| Segment {
                start: s.t0_ms as f64 / 1000.,
                end: s.t1_ms as f64 / 1000.,
                text: s.text,
            })
            .collect(),
    })
}

pub(crate) fn transcribe(
    asset: Asset,
    dir: &Path,
    audio: &[f32],
    lang: &str,
    cancel: &AtomicBool,
    token: &CancelToken,
) -> Result<Transcript> {
    let mut session = open(asset, dir, cancel)?;
    session.set_cancel_token(token);
    run(&mut session, audio, lang)
}

/// The better model of a call, which writes the final text of each turn.
pub(crate) struct Finisher(Mutex<Session>);

impl Finisher {
    /// The most accurate installed model, if any.
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let Some(asset) = [QWEN, WHISPER].into_iter().find(|a| a.exists(dir)) else {
            return Ok(None);
        };
        let session = open(asset, dir, &AtomicBool::new(false))?;
        let this = Self(Mutex::new(session));
        // The first run sets up buffers; do it before anyone waits for it.
        let _ = this.text(&[0.; RATE], "en");
        Ok(Some(this))
    }

    /// The words of one turn, empty when there are none.
    pub fn text(&self, audio: &[f32], lang: &str) -> Result<String> {
        let mut padded = audio.to_vec();
        padded.resize(audio.len().max(RATE), 0.);
        let mut session = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Ok(run(&mut session, &padded, lang)?.text)
    }
}
