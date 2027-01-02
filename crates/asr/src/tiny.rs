use crate::gguf::{CallLanguage, Finisher, ACCURATE};
use crate::weights::{EN, LID, VAD, ZH};
use crate::{check_cancel, language, threads, Segment, Transcript, RATE};
use anyhow::{ensure, Result};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use tinyasr::{lid, Event, Files, Models, Session, Transcription, Vad, VadState, Word};

pub(super) mod phone;

// Silero processes 32 ms at a time. Keep the consonants just before onset,
// and don't change languages on short pauses within a phrase.
const FRAME: usize = 512;
const PRE_ROLL: usize = 6 * FRAME;
const PAUSE: usize = 19 * FRAME;
// After this much speech without a pause, the next short one ends the turn.
/// Start writing the final text before it is certain that the turn is over.
const EARLY: usize = 9 * FRAME;
/// A few words are written fast, and need no such caution.
const SHORT_EARLY: usize = 5 * FRAME;
/// Ask the online service at any pause: its answer is slow but costs nothing
/// here.
const ASK: usize = 3 * FRAME;
/// Speech too short to be understood without knowing what it answers.
const FEW_WORDS: usize = 42 * FRAME;
const LONG_TURN: usize = 15 * RATE;
const SHORT_PAUSE: usize = 6 * FRAME;
pub(super) const LIVE_PREFIX: usize = 2 * RATE;
const CHINESE: &str = "zh-Hans";

#[derive(Default)]
struct Activity {
    state: VadState,
    speaking: bool,
    quiet: usize,
}

impl Activity {
    /// True once per speech-to-silence transition, never on leading silence.
    fn ended(&mut self, vad: &Vad, frame: &[f32], pause: usize) -> bool {
        let p = vad.chunk(&mut self.state, frame);
        self.update(p, pause)
    }

    fn update(&mut self, p: f32, pause: usize) -> bool {
        if p >= 0.5 || (self.speaking && p > 0.35) {
            self.speaking = true;
            self.quiet = 0;
        } else if self.speaking {
            self.quiet += FRAME;
            if self.quiet >= pause {
                self.speaking = false;
                self.quiet = 0;
                return true;
            }
        }
        false
    }
}

struct Detector {
    vad: Vad,
    lid: lid::Model,
}

impl Detector {
    fn load(dir: &Path, vad: &[u8], cancel: &AtomicBool) -> Result<Self> {
        let vad = Vad::from_onnx(vad).map_err(anyhow::Error::msg)?;
        let mut lid =
            lid::Model::from_bytes(&LID.load(dir, cancel)?).map_err(anyhow::Error::msg)?;
        lid.set_threads(threads());
        Ok(Self { vad, lid })
    }

    fn choose(&self, audio: &[f32]) -> Result<&'static str> {
        // Our VAD already isolated this utterance. Ask for the exact decoder codes.
        match self.lid.detect(audio, &[CHINESE, "en"]) {
            Some((code, _)) if code == CHINESE => Ok(CHINESE),
            Some((code, _)) if code == "en" => Ok("en"),
            _ => anyhow::bail!("Could not identify speech language"),
        }
    }
}

fn decoder(dir: &Path, vad: &[u8], lang: &str, cancel: &AtomicBool) -> Result<Models> {
    let asset = if lang == CHINESE { ZH } else { EN };
    let asr = asset.load(dir, cancel)?;
    check_cancel(cancel)?;
    let mut model = Models::load(Files { asr: &asr, vad }).map_err(anyhow::Error::msg)?;
    // Require the exact writing system rather than accepting a base-language fallback.
    ensure!(
        model.langs().contains(&lang),
        "Missing TinyASR language {lang}"
    );
    model.set_threads(threads());
    Ok(model)
}

fn text(words: impl IntoIterator<Item = Word>, after_commit: bool) -> String {
    let mut out = String::new();
    for word in words {
        if (after_commit || !out.is_empty()) && !word.join {
            out.push(' ');
        }
        out.push_str(&word.text);
    }
    out
}

fn seconds(samples: usize) -> f64 {
    samples as f64 / RATE as f64
}

pub(super) fn transcribe(
    dir: &Path,
    audio: &[f32],
    lang: &str,
    cancel: &AtomicBool,
) -> Result<Transcript> {
    let vad = VAD.load(dir, cancel)?;
    let detector = (lang == "auto")
        .then(|| Detector::load(dir, &vad, cancel))
        .transpose()?;
    // Single-language recordings need only one decoder. Reuse it across pauses.
    let (mut zh, mut en) = (None, None);
    let mut segments = Vec::new();
    let mut decode = |start: usize, end: usize| -> Result<()> {
        check_cancel(cancel)?;
        let part = &audio[start..end];
        let code = match &detector {
            Some(d) => d.choose(part)?,
            None if lang == "zh" => CHINESE,
            None => "en",
        };
        let slot = if code == CHINESE { &mut zh } else { &mut en };
        if slot.is_none() {
            *slot = Some(decoder(dir, &vad, code, cancel)?);
        }
        check_cancel(cancel)?;
        let model = slot.as_ref().unwrap();
        let mut transcription =
            Transcription::new(model, code, tinyasr::DEFAULT_BEAM).map_err(anyhow::Error::msg)?;
        // Drain ready pieces between pushes to bound the decoder's audio window.
        let mut chunks = part.chunks(RATE).peekable();
        while let Some(chunk) = chunks.next() {
            check_cancel(cancel)?;
            transcription.push(chunk);
            if chunks.peek().is_none() {
                transcription.finish();
            }
            for words in transcription.by_ref() {
                check_cancel(cancel)?;
                if let (Some(first), Some(last)) = (words.first(), words.last()) {
                    segments.push(Segment {
                        start: seconds(start) + first.start as f64,
                        end: (seconds(start) + last.end as f64).min(seconds(end)),
                        text: text(words, false),
                    });
                }
            }
        }
        Ok(())
    };
    if let Some(d) = &detector {
        let mut activity = Activity::default();
        let mut start = 0;
        for (i, frame) in audio.chunks_exact(FRAME).enumerate() {
            check_cancel(cancel)?;
            let end = (i + 1) * FRAME;
            if activity.ended(&d.vad, frame, PAUSE) {
                decode(start, end)?;
                start = end;
            } else if !activity.speaking {
                start = start.max(end.saturating_sub(PRE_ROLL));
            }
        }
        if activity.speaking {
            decode(start, audio.len())?;
        }
    } else {
        decode(0, audio.len())?;
    }
    let text = segments
        .iter()
        .map(|s| s.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    ensure!(!text.trim().is_empty(), "No speech was recognized");
    Ok(Transcript { text, segments })
}

/// Shared read-only weights. Load once, then start a session on each speaker's
/// worker thread. With Qwen3-ASR or Whisper in the same folder,
/// TinyASR supplies the provisional text and that model the final text of each
/// turn. No microphone, runtime, or network is involved.
pub struct TinyAsr {
    detector: Detector,
    zh: Models,
    en: Models,
    finisher: Option<Finisher>,
}

impl TinyAsr {
    pub fn load(dir: &Path) -> Result<Self> {
        let cancel = AtomicBool::new(false);
        let vad = VAD.load(dir, &cancel)?;
        Ok(Self {
            detector: Detector::load(dir, &vad, &cancel)?,
            zh: decoder(dir, &vad, CHINESE, &cancel)?,
            en: decoder(dir, &vad, "en", &cancel)?,
            finisher: Finisher::load(dir, ACCURATE)?,
        })
    }

    pub fn session(&self, lang: Option<&str>) -> Result<TinySession<'_>> {
        self.resume(lang, Arc::default())
    }

    /// Another session of the same person, whose languages are in `history`.
    pub fn resume(
        &self,
        lang: Option<&str>,
        history: Arc<Mutex<CallLanguage>>,
    ) -> Result<TinySession<'_>> {
        Ok(TinySession {
            models: self,
            lang: language(lang)?,
            history,
            activity: Activity::default(),
            interruption: phone::Interruption::default(),
            decoder: None,
            frame: Vec::with_capacity(FRAME),
            samples: 0,
            probability: None,
            committed: false,
            speech: Vec::new(),
            draft: String::new(),
            remote: None,
            context: Arc::default(),
            voiced: 0,
            asked: None,
            early: None,
        })
    }
}

#[derive(Debug, PartialEq)]
pub enum StreamEvent {
    /// Someone is clearly talking: 256 ms of audible speech, once per turn and
    /// long before its first words.
    Speaking,
    /// Append to final text. Never revised.
    Commit(String),
    /// Replace the entire provisional suffix, including when empty.
    Partial(String),
    /// Pause or explicit finish. `at` is seconds from session start; the model
    /// may not have reported a turn-end probability before the final flush.
    Eou { at: f64, probability: Option<f32> },
}

// A finisher replaces the entire draft, including any words TinyASR already
// froze. Without one, the words were committed as they arrived.
fn publish_final(output: &mut Vec<StreamEvent>, text: String, draft: &mut String) {
    let draft = std::mem::take(draft);
    let text = if text.is_empty() { draft } else { text };
    output.push(StreamEvent::Partial(String::new()));
    if !text.is_empty() {
        output.push(StreamEvent::Commit(text));
    }
}

/// Recognizes one turn somewhere else, in place of the installed finisher. None
/// if that failed; the finisher writes that turn.
#[derive(Clone)]
pub struct Remote {
    /// Gets the turn and its language, if that is beyond doubt.
    pub text: Arc<dyn Fn(&[f32], Option<&'static str>) -> Option<String> + Send + Sync>,
    /// Whether it also gets the context, and so can understand a few words.
    pub reads_context: bool,
}

/// Per-speaker state. Drop to discard unfinished speech without flushing it.
pub struct TinySession<'a> {
    models: &'a TinyAsr,
    lang: &'static str,
    history: Arc<Mutex<CallLanguage>>,
    activity: Activity,
    interruption: phone::Interruption,
    decoder: Option<Session<'a>>,
    frame: Vec<f32>,
    samples: usize,
    probability: Option<f32>,
    committed: bool,
    /// Initial audio until the draft starts; the whole turn with a finisher.
    speech: Vec<f32>,
    draft: String,
    remote: Option<Remote>,
    context: Arc<Mutex<String>>,
    /// Samples with a voice in this turn.
    voiced: usize,
    /// The service's text if nothing more is said.
    asked: Option<JoinHandle<Option<String>>>,
    /// The final text if nothing more is said, and what it taught.
    early: Option<(String, CallLanguage)>,
}

impl TinySession<'_> {
    pub fn with_remote(mut self, remote: Option<Remote>) -> Self {
        self.remote = remote;
        self
    }

    /// What was last said to this person; read at the end of each short turn.
    pub fn with_context(mut self, context: Arc<Mutex<String>>) -> Self {
        self.context = context;
        self
    }

    /// Whether these few words are best recognized here, where the context can
    /// be told. The service guesses at them, often in another language.
    fn few_words(&self) -> bool {
        let finisher = self.models.finisher.as_ref();
        self.voiced < FEW_WORDS
            && !self.remote.as_ref().is_some_and(|r| r.reads_context)
            && finisher.is_some_and(|f| f.reads_context)
            && self.known(0).is_some()
    }

    /// The language of a turn of this length, if that is beyond doubt.
    fn known(&self, samples: usize) -> Option<&'static str> {
        if self.lang != "auto" {
            return Some(self.lang);
        }
        let history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        history.known(samples)
    }

    /// Whether another model writes the final text of each turn.
    fn rewrites(&self) -> bool {
        self.remote.is_some() || self.models.finisher.is_some()
    }

    /// Feed any number of mono 16 kHz samples. Invalid input consumes nothing.
    pub fn push(&mut self, mut audio: &[f32]) -> Result<Vec<StreamEvent>> {
        ensure!(
            audio.iter().all(|s| (-1.0..=1.0).contains(s)),
            "Expected finite PCM in [-1, 1]"
        );
        let mut output = Vec::new();
        while !audio.is_empty() {
            let (part, rest) = audio.split_at(audio.len().min(FRAME - self.frame.len()));
            self.frame.extend_from_slice(part);
            self.samples += part.len();
            audio = rest;
            if self.frame.len() == FRAME {
                let pause = if self.rewrites() && self.speech.len() > LONG_TURN {
                    SHORT_PAUSE
                } else {
                    PAUSE
                };
                let vad = &self.models.detector.vad;
                let speaking = self.activity.speaking;
                let end = self.activity.ended(vad, &self.frame, pause);
                if !speaking {
                    self.interruption = Default::default();
                }
                if self.activity.speaking
                    && self
                        .interruption
                        .push(&self.frame, self.activity.quiet == 0)
                {
                    output.push(StreamEvent::Speaking);
                }
                self.feed(end, &mut output)?;
                if !self.activity.speaking {
                    self.voiced = 0;
                } else if self.activity.quiet == 0 {
                    self.voiced += FRAME;
                    self.early = None;
                    self.asked = None;
                } else {
                    self.prepare();
                }
            }
        }
        Ok(output)
    }

    pub fn finish(mut self) -> Result<Vec<StreamEvent>> {
        let mut output = Vec::new();
        if self.activity.speaking {
            self.feed(true, &mut output)?;
        }
        Ok(output)
    }

    fn feed(&mut self, end: bool, output: &mut Vec<StreamEvent>) -> Result<()> {
        if self.decoder.is_none() {
            self.speech.append(&mut self.frame);
            if !end && !self.activity.speaking {
                self.speech
                    .drain(..self.speech.len().saturating_sub(PRE_ROLL));
                return Ok(());
            }
            if !end && self.lang == "auto" && self.speech.len() < LIVE_PREFIX {
                return Ok(());
            }
        } else if self.rewrites() {
            self.speech.extend_from_slice(&self.frame);
        }
        if !end {
            return self.decode_draft(output);
        }

        // TinyASR's finish re-decodes the open sentence. Only pay for that
        // when we actually need its words. A short turn may have no draft yet.
        let text = match self.early.take().or_else(|| self.finished()) {
            Some((text, learned)) => {
                *self.history.lock().unwrap_or_else(|e| e.into_inner()) = learned;
                text
            }
            None => String::new(),
        };
        if text.is_empty() {
            self.decode_draft(output)?;
            let events = self.decoder.take().unwrap().finish();
            self.events(events, output);
        } else {
            self.decoder = None;
            self.frame.clear();
        }
        self.speech = Vec::new();
        self.committed = false;
        if self.rewrites() {
            publish_final(output, text, &mut self.draft);
        }
        output.push(StreamEvent::Eou {
            at: seconds(self.samples),
            probability: self.probability.take(),
        });
        Ok(())
    }

    /// Starts on the final text during a pause.
    fn prepare(&mut self) {
        let few = self.few_words();
        let remote = self.remote.as_ref().filter(|_| !few);
        if let Some(remote) = remote.filter(|_| self.activity.quiet == ASK) {
            let (ask, speech) = (remote.text.clone(), self.speech.clone());
            let lang = self.known(speech.len());
            self.asked = Some(std::thread::spawn(move || ask(&speech, lang)));
        }
        let early = if few { SHORT_EARLY } else { EARLY };
        if self.activity.quiet == early && self.asked.is_none() {
            self.early = self.finished();
        }
    }

    /// The final text of the turn so far. Learns nothing yet.
    fn finished(&mut self) -> Option<(String, CallLanguage)> {
        let few = self.few_words();
        let asked = self.asked.take();
        let finisher = self.models.finisher.as_ref();
        if !self.rewrites() {
            return None;
        }
        let onset = match &self.decoder {
            Some(session) => Some(session.lang()),
            // The turn ended before TinyASR started. Only run TinyLID.
            None if self.lang == "auto" && finisher.is_none_or(|f| f.qwen) => {
                self.models.detector.choose(&self.speech).ok()
            }
            None => None,
        };
        let known = self.history.lock().unwrap_or_else(|e| e.into_inner());
        let learned = Mutex::new(known.clone());
        drop(known);
        let remote = match (asked, &self.remote) {
            (Some(asked), _) => asked.join().ok().flatten(),
            (None, Some(remote)) if !few => {
                (remote.text)(&self.speech, self.known(self.speech.len()))
            }
            _ => None,
        };
        let remote = remote.filter(|text| {
            let mut learned = learned.lock().unwrap_or_else(|e| e.into_inner());
            learned.accept(text, self.lang, onset, self.speech.len())
        });
        let context = self.context.lock().unwrap_or_else(|e| e.into_inner());
        let context = context.clone();
        let text = match (remote, finisher) {
            (Some(text), _) => text,
            (None, Some(finisher)) => finisher
                .text(
                    &self.speech,
                    self.lang,
                    onset,
                    &learned,
                    if few { &context } else { "" },
                )
                .unwrap_or_default(),
            (None, None) => String::new(),
        };
        Some((
            text,
            learned.into_inner().unwrap_or_else(|e| e.into_inner()),
        ))
    }

    fn decode_draft(&mut self, output: &mut Vec<StreamEvent>) -> Result<()> {
        if let Some(session) = &mut self.decoder {
            let events = session.push(&self.frame);
            self.frame.clear();
            self.events(events, output);
        } else {
            let code = match self.lang {
                "auto" => self.models.detector.choose(&self.speech)?,
                "zh" => CHINESE,
                _ => "en",
            };
            let model = if code == CHINESE {
                &self.models.zh
            } else {
                &self.models.en
            };
            let mut session =
                Session::new(model, code, Default::default()).map_err(anyhow::Error::msg)?;
            self.events(session.push(&self.speech), output);
            if !self.rewrites() {
                self.speech.clear();
            }
            self.decoder = Some(session);
        }
        Ok(())
    }

    fn events(&mut self, events: Vec<Event>, output: &mut Vec<StreamEvent>) {
        for event in events {
            match event {
                Event::Commit(words) => {
                    let chunk = text(words, self.committed);
                    self.committed |= !chunk.is_empty();
                    output.push(if self.rewrites() {
                        self.draft.push_str(&chunk);
                        StreamEvent::Partial(self.draft.clone())
                    } else {
                        StreamEvent::Commit(chunk)
                    });
                }
                Event::Partial { open, tail } => output.push(StreamEvent::Partial(format!(
                    "{}{}",
                    self.draft,
                    text(open.into_iter().chain(tail), self.committed)
                ))),
                Event::Eou { p, .. } => self.probability = Some(p),
                // No paragraph formatter is loaded.
                Event::Replace(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_replaces_the_draft_once_or_falls_back_on_empty_output() {
        for (result, expected) in [("final", "final"), ("", "draft")] {
            let mut draft = String::from("draft");
            let mut output = Vec::new();
            publish_final(&mut output, result.into(), &mut draft);
            assert!(draft.is_empty());
            assert_eq!(
                output,
                [
                    StreamEvent::Partial(String::new()),
                    StreamEvent::Commit(expected.into())
                ]
            );
            output.clear();
            publish_final(&mut output, String::new(), &mut draft);
            assert_eq!(output, [StreamEvent::Partial(String::new())]);
        }
    }

    #[test]
    fn only_a_sustained_pause_ends_a_turn_once() {
        let mut activity = Activity::default();
        assert!(!(0..40).any(|_| activity.update(0.1, PAUSE)));
        assert!(!activity.update(0.9, PAUSE));
        assert!(!(0..18).any(|_| activity.update(0.1, PAUSE)));
        assert!(!activity.update(0.4, PAUSE)); // still speech by hysteresis
        assert!(!(0..18).any(|_| activity.update(0.1, PAUSE)));
        assert!(activity.update(0.1, PAUSE));
        assert!(!(0..40).any(|_| activity.update(0.1, PAUSE)));
        assert!(!activity.speaking);
    }

    #[test]
    fn preserves_word_boundaries_without_spacing_chinese_characters() {
        let word = |s: &str, join| Word {
            text: s.into(),
            join,
            start: 0.,
            end: 0.,
        };
        assert_eq!(text([word("你", false), word("好", true)], false), "你好");
        assert_eq!(text([word("好", true)], true), "好");
        assert_eq!(text([word("world", false)], true), " world");
        assert_eq!(text([], true), "");
        assert_eq!(
            text([word("hello", false), word("world", false)], false),
            "hello world"
        );
    }
}
