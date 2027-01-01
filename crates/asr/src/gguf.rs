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
    Ok(
        Model::load_with(path, &options)?.session_with(&SessionOptions {
            n_threads: threads(),
            ..Default::default()
        })?,
    )
}

fn run(session: &mut Session, audio: &[f32], lang: &str) -> Result<transcribe_cpp::Transcript> {
    let options = RunOptions {
        language: (lang != "auto").then(|| lang.to_owned()),
        timestamps: TimestampKind::Auto,
        ..Default::default()
    };
    match session.run(audio, &options) {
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
        ) => Ok(*partial),
        result => Ok(result?),
    }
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
    let result = run(&mut session, audio, lang)?;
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

/// Per speaker, never shared with the model. Keep no words or audio.
#[derive(Default)]
pub(crate) struct CallLanguage {
    english_turns_left: u8,
}

impl CallLanguage {
    // On short turns, require two independent votes: TinyLID on the current
    // onset and an unprompted Qwen decode nearby. Leave longer turns and
    // possible switches multilingual, even when the previous turn was English.
    fn hint(&self, onset: Option<&str>, samples: usize) -> &'static str {
        if self.english_turns_left > 0 && onset == Some("en") && samples < 5 * RATE {
            "en"
        } else {
            "auto"
        }
    }

    fn observe(&mut self, detected: Option<&str>, draft: Option<&str>) {
        self.english_turns_left = match (detected, draft) {
            (Some("en"), Some(_)) => 2,
            // Forced decodes have no detected language. Neither those nor
            // brief interjections can renew a hint. If TinyLID and Qwen
            // disagree about switching to Chinese, age it out the same way.
            (None, _) | (_, None) | (Some("zh"), Some("en")) => {
                self.english_turns_left.saturating_sub(1)
            }
            _ => 0,
        };
    }
}

/// The better model of a call, which writes the final text of each turn.
pub(crate) struct Finisher {
    session: Mutex<Session>,
    pub(super) qwen: bool,
}

// VAD leaves little before the first consonant. Give English turns a quiet
// lead-in without waiting for more audio or shifting the speaker's timestamps.
fn turn_audio(audio: &[f32], lead: usize) -> Vec<f32> {
    let mut padded = vec![0.; (lead + audio.len()).max(RATE)];
    padded[lead..lead + audio.len()].copy_from_slice(audio);
    padded
}

impl Finisher {
    /// The most accurate installed model, if any.
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let qwen = QWEN.exists(dir);
        let asset = if qwen { QWEN } else { WHISPER };
        if !qwen && !asset.exists(dir) {
            return Ok(None);
        }
        let session = open(asset, dir, &AtomicBool::new(false))?;
        let this = Self {
            session: Mutex::new(session),
            qwen,
        };
        // The first run sets up buffers; do it before anyone waits for it.
        let _ = this.text(&[0.; RATE], "en", None, &mut CallLanguage::default());
        Ok(Some(this))
    }

    /// The words of one turn, empty when there are none.
    pub fn text(
        &self,
        audio: &[f32],
        lang: &str,
        onset: Option<&str>,
        history: &mut CallLanguage,
    ) -> Result<String> {
        // Padding all turns also changes Chinese homophones after a switch.
        let english = lang == "en" || (lang == "auto" && onset == Some("en"));
        let lead = if self.qwen && english { RATE / 2 } else { 0 };
        let padded = turn_audio(audio, lead);
        let auto = self.qwen && lang == "auto";
        let hint = if auto {
            history.hint(onset, audio.len())
        } else {
            lang
        };
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let result = run(&mut session, &padded, hint);
        if auto {
            let detected = result
                .as_ref()
                .ok()
                .filter(|r| !r.text.trim().is_empty())
                .and_then(|r| r.language.as_deref());
            let draft = onset.filter(|_| audio.len() >= crate::tiny::LIVE_PREFIX);
            history.observe(detected, draft);
        }
        Ok(result?.text.trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_hints_expire_and_do_not_cross_speakers_or_switches() {
        let mut speaker = CallLanguage::default();
        let short = 3 * RATE;
        speaker.observe(Some("en"), None);
        assert_eq!(speaker.hint(Some("en"), short), "auto");
        speaker.observe(Some("en"), Some("en"));
        assert_eq!(speaker.hint(Some("en"), short), "en");
        assert_eq!(CallLanguage::default().hint(Some("en"), short), "auto");
        assert_eq!(speaker.hint(Some("zh-Hans"), short), "auto");
        assert_eq!(speaker.hint(None, RATE), "auto");
        assert_eq!(speaker.hint(Some("en"), 5 * RATE), "auto");
        speaker.observe(Some("zh"), None);
        assert_eq!(speaker.hint(Some("en"), short), "en");
        speaker.observe(None, Some("en"));
        assert_eq!(speaker.hint(Some("en"), short), "auto");
        speaker.observe(Some("en"), Some("en"));
        speaker.observe(Some("zh"), Some("en"));
        assert_eq!(speaker.hint(Some("en"), short), "en");
        speaker.observe(Some("zh"), Some("zh-Hans"));
        assert_eq!(speaker.hint(Some("en"), short), "auto");
    }

    #[test]
    fn quiet_lead_keeps_the_whole_turn_and_minimum_duration() {
        let short = turn_audio(&[0.25, -0.5], RATE / 2);
        assert_eq!(short.len(), RATE);
        assert_eq!(&short[RATE / 2..RATE / 2 + 2], &[0.25, -0.5]);
        assert!(short[..RATE / 2].iter().all(|&s| s == 0.));
        assert!(short[RATE / 2 + 2..].iter().all(|&s| s == 0.));
        let long = vec![0.25; RATE * 2];
        assert_eq!(&turn_audio(&long, RATE / 2)[RATE / 2..], &long);
        assert_eq!(turn_audio(&long, 0), long);
    }
}
