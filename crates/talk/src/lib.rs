//! Talking to dcl through this computer's microphone and speakers. The host
//! supplies the recognizer and the voice, and passes on what was said.
mod device;
mod echo;
mod mouth;

pub use mouth::Mouth;

use anyhow::Result;
use deepseek_code_asr::{PhoneEvent, PhoneSession};
use deepseek_code_foundation::speech_text::recites;
use deepseek_code_im::calls::Voice;
use deepseek_code_speech_services::{recognize, Hints, SpeechService};
use device::{Block, Devices, Speaker};
use echo::Canceller;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Silence that ends a turn. People pause longer over a task than in a call.
const PAUSE_MS: usize = 700;
/// Exact silence this long means that the system withholds the microphone.
const WITHHELD: usize = 4 * echo::HZ;

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// The words of one turn.
    Heard(String),
    /// Something the user has to know. The conversation goes on.
    Problem(String),
    /// The conversation is over.
    Stopped(String),
}

/// Listens until it is dropped.
pub struct Talk {
    pub mouth: Arc<Mouth>,
    _devices: Devices,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Talk {
    fn drop(&mut self) {
        self.mouth.interrupt();
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// One turn of the person, with whether dcl was speaking when it began.
struct Turn {
    audio: Vec<f32>,
    over: bool,
}

impl Talk {
    pub async fn start(
        recognizer: Arc<dyn SpeechService>,
        voice: Arc<dyn Voice>,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Event>)> {
        let detector = tokio::task::spawn_blocking(|| PhoneSession::turns(PAUSE_MS)).await??;
        let (events, heard) = mpsc::unbounded_channel();
        let speaker = Arc::new(Speaker::default());
        let (mouth, speaking) = Mouth::new(voice, speaker.clone(), events.clone());
        let mouth = Arc::new(mouth);
        let (blocks, captured) = std::sync::mpsc::sync_channel(256);
        let problem = events.clone();
        let devices = tokio::task::spawn_blocking(move || {
            Devices::open(speaker, blocks, move |text| {
                let _ = problem.send(Event::Stopped(text));
            })
        })
        .await??;
        let (turns, mut recorded) = mpsc::unbounded_channel::<Turn>();
        let ear = Ear {
            canceller: Canceller::new()?,
            detector,
            mouth: mouth.clone(),
            recognizer: recognizer.clone(),
            runtime: tokio::runtime::Handle::current(),
            turns,
            over: false,
            sustained: false,
            quiet: Some(0),
            events: events.clone(),
        };
        std::thread::Builder::new()
            .name("voice".into())
            .spawn(move || ear.listen(captured))?;
        let said = mouth.clone();
        let words = tokio::spawn(async move {
            while let Some(turn) = recorded.recv().await {
                let context = said.said();
                let pcm: Vec<_> = turn.audio.iter().map(|s| (s * 32768.) as i16).collect();
                let hints = Hints {
                    language: None,
                    context: context.clone(),
                };
                let event = match recognize(recognizer.as_ref(), &pcm, hints).await {
                    Ok(text) if stray(&text) || (turn.over && recites(&text, &context)) => {
                        said.resume();
                        continue;
                    }
                    Ok(text) => Event::Heard(text.trim().to_owned()),
                    Err(e) => {
                        said.resume();
                        Event::Problem(format!("Speech was not recognized: {e:#}"))
                    }
                };
                if events.send(event).is_err() {
                    break;
                }
            }
        });
        let talk = Self {
            mouth,
            _devices: devices,
            tasks: vec![words, speaking],
        };
        Ok((talk, heard))
    }
}

/// Sounds without words are not a message.
fn stray(text: &str) -> bool {
    const SOUNDS: [&str; 12] = [
        "um", "uh", "uhm", "umm", "hmm", "mm", "mhm", "ah", "er", "嗯", "呃", "啊",
    ];
    let words = text.to_lowercase();
    let mut words = words
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty());
    words.all(|w| SOUNDS.contains(&w))
}

/// Finds the turns in what the microphone hears beside dcl's own voice.
struct Ear {
    canceller: Canceller,
    detector: PhoneSession,
    mouth: Arc<Mouth>,
    recognizer: Arc<dyn SpeechService>,
    runtime: tokio::runtime::Handle,
    turns: mpsc::UnboundedSender<Turn>,
    over: bool,
    sustained: bool,
    /// Samples of exact silence since the beginning, until there is any sound.
    quiet: Option<usize>,
    events: mpsc::UnboundedSender<Event>,
}

impl Ear {
    fn listen(mut self, blocks: std::sync::mpsc::Receiver<Block>) {
        while let Ok(block) = blocks.recv() {
            let result = match block {
                Block::Played(rate, samples) => self.canceller.played(rate, &samples),
                Block::Captured(rate, samples) => self.captured(rate, &samples),
            };
            if let Err(e) = result {
                let text = format!("Voice stopped: {e:#}");
                let _ = self.events.send(Event::Stopped(text));
                return;
            }
        }
    }

    fn captured(&mut self, rate: u32, samples: &[f32]) -> Result<()> {
        if let Some(quiet) = &mut self.quiet {
            if samples.iter().any(|s| *s != 0.) {
                self.quiet = None;
            } else {
                *quiet += samples.len() * echo::HZ / rate as usize;
                if *quiet >= WITHHELD {
                    self.quiet = None;
                    let text = "The microphone delivers only silence. Allow this terminal to use it in the system's privacy settings, or unmute it.";
                    let _ = self.events.send(Event::Problem(text.into()));
                }
            }
        }
        for frame in self.canceller.captured(rate, samples)? {
            let frame = frame.map(|s| (s * 32767.) as i16);
            match self.detector.push(&frame)? {
                Some(PhoneEvent::Start) => {
                    self.over = self.mouth.speaking();
                    self.sustained = false;
                    let recognizer = self.recognizer.clone();
                    self.runtime
                        .spawn(async move { recognizer.connect().await });
                }
                // A cough or a rest of the echo must not stop the answer.
                Some(PhoneEvent::Sustained) => {
                    self.sustained = true;
                    self.mouth.interrupt();
                }
                Some(PhoneEvent::End(audio)) if !self.over || self.sustained => {
                    let over = self.over;
                    let _ = self.turns.send(Turn { audio, over });
                }
                _ => (),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sounds_without_words_are_not_sent() {
        for text in ["", " ", "Hmm.", "Uh, um…", "嗯。", "啊，呃"] {
            assert!(stray(text), "{text}");
        }
        for text in ["No.", "嗯，好的", "Um, run the tests", "停"] {
            assert!(!stray(text), "{text}");
        }
    }

    struct Echo(Vec<i16>);

    #[async_trait::async_trait]
    impl Voice for Echo {
        async fn speak(
            &self,
            _: &str,
            _: &str,
            output: &mpsc::Sender<Vec<i16>>,
            _: &tokio_util::sync::CancellationToken,
        ) -> Result<()> {
            for frame in self.0.chunks(480) {
                let _ = output.send(frame.to_vec()).await;
            }
            Ok(())
        }
    }

    /// Says how long each turn was.
    struct Counter;

    #[async_trait::async_trait]
    impl SpeechService for Counter {
        fn name(&self) -> &'static str {
            "test"
        }
        fn voices(&self) -> &'static [&'static str] {
            &[]
        }
        fn ready(&self) -> bool {
            true
        }
        async fn connect(&self) {}
        async fn recognize(&self, pcm: &[i16], _: &Hints) -> Result<String> {
            let bytes: Vec<_> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
            std::fs::write(std::env::temp_dir().join("voice-turn.raw"), bytes)?;
            Ok(format!("{} ms", pcm.len() / 16))
        }
        async fn speak(
            &self,
            _: &str,
            _: &str,
        ) -> Result<deepseek_code_speech_services::SpeechStream> {
            anyhow::bail!("unused")
        }
    }

    /// dcl says DCL_TEST_SAYS (24 kHz PCM16) and must not hear itself. Then the
    /// command DCL_TEST_PERSON plays somebody's voice, which must be heard.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "uses the microphone and the speakers"]
    async fn hears_a_person_and_not_itself() {
        let says = std::fs::read(std::env::var("DCL_TEST_SAYS").unwrap()).unwrap();
        let says: Vec<_> = says
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        let (talk, mut events) = Talk::start(Arc::new(Counter), Arc::new(Echo(says)))
            .await
            .unwrap();
        let mut listen = async |seconds| {
            let mut heard = vec![];
            let end = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds);
            while let Ok(Some(event)) = tokio::time::timeout_at(end, events.recv()).await {
                println!("{event:?}");
                heard.push(event);
            }
            heard
        };
        let person = || {
            let command = std::env::var("DCL_TEST_PERSON").unwrap();
            std::process::Command::new("sh")
                .args(["-c", &command])
                .spawn()
                .unwrap()
        };
        listen(5).await;
        println!("dcl speaks");
        talk.mouth.text("Hello.\n");
        talk.mouth.next();
        assert_eq!(listen(8).await, [], "it heard itself");
        println!("a person speaks");
        person();
        assert!(matches!(listen(7).await[..], [Event::Heard(_), ..]));
        println!("a person talks over dcl");
        talk.mouth.text("Hello.\n");
        talk.mouth.next();
        listen(1).await;
        assert!(talk.mouth.speaking());
        person();
        let heard = listen(7).await;
        assert!(!talk.mouth.speaking());
        assert!(matches!(heard[..], [Event::Heard(_), ..]));
    }
}
