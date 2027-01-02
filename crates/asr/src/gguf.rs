//! Whisper and Qwen3-ASR, both run by transcribe.cpp.
use crate::weights::{Asset, QWEN, QWEN_LARGE, WHISPER};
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

fn run(
    session: &mut Session,
    audio: &[f32],
    lang: &str,
    context: &str,
) -> Result<transcribe_cpp::Transcript> {
    let options = RunOptions {
        language: (lang != "auto").then(|| lang.to_owned()),
        timestamps: TimestampKind::Auto,
        prompt: (!context.is_empty()).then(|| context.to_owned()),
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
    let result = run(&mut session, audio, lang, "")?;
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

/// Turns shorter than this are often too little to tell the language from.
const SHORT: usize = 3 * RATE;

/// The languages one person has spoken in a call. Keep no words or audio.
#[derive(Clone, Default)]
pub struct CallLanguage {
    english_turns_left: u8,
    /// Samples of speech that showed each language beyond doubt.
    english: usize,
    chinese: usize,
}

impl CallLanguage {
    // Interjections of someone who only speaks English come out as Chinese
    // characters. Trust what they spoke so far over the sound of a short turn.
    // For people who speak both, require two independent votes: TinyLID on the
    // current onset and an unprompted Qwen decode nearby. Leave longer turns
    // and possible switches multilingual.
    fn hint(&self, onset: Option<&str>, samples: usize) -> &'static str {
        if samples < SHORT && self.english > 4 * self.chinese {
            "en"
        } else if samples < SHORT && self.chinese > 4 * self.english {
            "zh"
        } else if self.english_turns_left > 0 && onset == Some("en") && samples < 5 * RATE {
            "en"
        } else {
            "auto"
        }
    }

    /// What a short turn of this person is in, if that is beyond doubt.
    pub(crate) fn known(&self) -> Option<&'static str> {
        Some(self.hint(None, 0)).filter(|&lang| lang != "auto")
    }

    /// Learns from a recognizer that cannot be told the language, unless it
    /// heard one that this person is not speaking.
    pub(crate) fn accept(
        &mut self,
        text: &str,
        lang: &str,
        onset: Option<&str>,
        samples: usize,
    ) -> bool {
        if text.is_empty() {
            return true;
        }
        let heard = if crate::mostly_chinese(text) {
            "zh"
        } else {
            "en"
        };
        let expected = if lang == "auto" {
            self.hint(onset, samples)
        } else {
            lang
        };
        if expected != "auto" && expected != heard {
            return false;
        }
        let draft = onset.filter(|_| samples >= crate::tiny::LIVE_PREFIX);
        self.observe(Some(heard), draft);
        self.learn(Some(heard), text, samples);
        true
    }

    /// `detected` is missing when the language was given to the model.
    fn learn(&mut self, detected: Option<&str>, text: &str, samples: usize) {
        match detected {
            // "OK" says nothing about a person's language.
            Some("en") if samples >= SHORT || text.split_whitespace().count() > 1 => {
                self.english += samples;
            }
            Some("zh") if samples >= SHORT => self.chinese += samples,
            _ => {}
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
    /// The small model repeats the context more often than it uses it.
    pub(super) reads_context: bool,
}

/// Without clear speech the model recites its context.
fn recites(text: &str, context: &str) -> bool {
    const RUN: usize = 24;
    let plain = |s: &str| -> String {
        let letters = s.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect()
    };
    let (text, context) = (plain(text), plain(context));
    let starts = text.char_indices().map(|(at, _)| &text[at..]);
    starts.take_while(|rest| rest.len() >= RUN).any(|rest| {
        let end = (RUN..).find(|&at| rest.is_char_boundary(at));
        end.is_some_and(|end| context.contains(&rest[..end]))
    })
}

// VAD leaves little before the first consonant. Give English turns a quiet
// lead-in without waiting for more audio or shifting the speaker's timestamps.
fn turn_audio(audio: &[f32], lead: usize) -> Vec<f32> {
    let mut padded = vec![0.; (lead + audio.len()).max(RATE)];
    padded[lead..lead + audio.len()].copy_from_slice(audio);
    padded
}

/// For a call whose text is read: accuracy first.
pub(crate) const ACCURATE: &[Asset] = &[QWEN_LARGE, QWEN, WHISPER];
/// For a telephone call, where somebody is waiting for the answer.
pub(crate) const QUICK: &[Asset] = &[QWEN, QWEN_LARGE, WHISPER];

impl Finisher {
    /// The first of these models that is installed, if any.
    pub fn load(dir: &Path, preferred: &[Asset]) -> Result<Option<Self>> {
        let Some(&asset) = preferred.iter().find(|a| a.exists(dir)) else {
            return Ok(None);
        };
        let qwen = asset != WHISPER;
        let session = open(asset, dir, &AtomicBool::new(false))?;
        let this = Self {
            session: Mutex::new(session),
            qwen,
            reads_context: asset == QWEN_LARGE,
        };
        // The first run sets up buffers; do it before anyone waits for it.
        let _ = this.text(&[0.; RATE], "en", None, &Mutex::default(), "");
        Ok(Some(this))
    }

    /// The words of one turn, empty when there are none. `context` is what the
    /// person may be answering.
    pub fn text(
        &self,
        audio: &[f32],
        lang: &str,
        onset: Option<&str>,
        history: &Mutex<CallLanguage>,
        context: &str,
    ) -> Result<String> {
        // Padding all turns also changes Chinese homophones after a switch.
        let english = lang == "en" || (lang == "auto" && onset == Some("en"));
        let lead = if self.qwen && english { RATE / 2 } else { 0 };
        let padded = turn_audio(audio, lead);
        let auto = self.qwen && lang == "auto";
        let mut hint = if auto {
            history
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .hint(onset, audio.len())
        } else {
            lang
        };
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let context = if self.reads_context && hint != "auto" {
            context
        } else {
            ""
        };
        let mut result = run(&mut session, &padded, hint, context);
        if result.as_ref().is_ok_and(|r| recites(&r.text, context)) {
            result = run(&mut session, &padded, hint, "");
        }
        // Accented words can pass for a language nobody in the call speaks.
        // Only Chinese and English are supported, so decide between those.
        let other = |r: &transcribe_cpp::Transcript| {
            !matches!(r.language.as_deref(), None | Some("en" | "zh"))
        };
        if hint == "auto" && auto && result.as_ref().is_ok_and(other) {
            let known = if onset == Some("en") { "en" } else { "zh" };
            hint = known;
            result = run(&mut session, &padded, known, "");
        }
        if auto {
            let spoken = result.as_ref().ok().filter(|r| !r.text.trim().is_empty());
            let detected = spoken
                .filter(|_| hint == "auto")
                .and_then(|r| r.language.as_deref());
            let draft = onset.filter(|_| audio.len() >= crate::tiny::LIVE_PREFIX);
            let mut history = history.lock().unwrap_or_else(|e| e.into_inner());
            history.observe(detected, draft);
            history.learn(detected, spoken.map_or("", |r| &r.text), audio.len());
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
    fn short_turns_follow_the_language_a_person_has_spoken() {
        let (short, long) = (RATE, 6 * RATE);
        let mut english = CallLanguage::default();
        english.learn(Some("en"), "Okay.", short);
        english.learn(Some("zh"), "嗯。", short);
        assert_eq!(english.hint(None, short), "auto");
        english.learn(Some("en"), "And hello.", short);
        assert_eq!(english.hint(Some("zh-Hans"), short), "en");
        assert_eq!(english.hint(None, long), "auto");
        // Once they spoke both at length, neither is taken for granted.
        english.learn(Some("en"), "Let me say a little more about that.", long);
        english.learn(Some("zh"), "我们换成中文说吧。", long);
        assert_eq!(english.hint(None, short), "auto");
        let mut chinese = CallLanguage::default();
        chinese.learn(Some("zh"), "我们换成中文说吧。", long);
        assert_eq!(chinese.hint(Some("en"), short), "zh");
    }

    #[test]
    fn a_remote_text_in_the_wrong_language_is_refused() {
        let (short, long) = (RATE, 6 * RATE);
        let mut person = CallLanguage::default();
        assert!(person.accept("Can you hear me?", "auto", None, short));
        assert!(!person.accept("行。", "auto", Some("en"), short));
        assert!(person.accept("Yes.", "auto", Some("en"), short));
        assert!(person.accept("嗯，can you order food for me?", "auto", None, short));
        assert!(crate::mostly_chinese("帮我搜一下 Marukame Udon 几点关门"));
        // Longer speech is no interjection.
        assert!(person.accept("我们换成中文说吧。", "auto", None, long));
        assert!(!person.accept("Hello.", "zh", None, long));
        assert!(person.accept("", "zh", None, long));
    }

    #[test]
    fn a_recited_context_is_noticed() {
        let question = "Got it, you're looking for noodles. What area should I search in? Honolulu";
        assert!(recites(
            "Honolulu. Got it, you're looking for noodles. What area should",
            question
        ));
        assert!(recites(
            "请问您想在哪个城市找面馆",
            "好的，请问您想在哪个城市找面馆？"
        ));
        for text in [
            "Honolulu.",
            "I'm looking for noodles in Honolulu.",
            "",
            "面馆",
        ] {
            assert!(!recites(text, question), "{text}");
        }
        assert!(!recites("Anything at all that was said", ""));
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
