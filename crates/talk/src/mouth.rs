//! Reads an answer aloud while it is being written.
use crate::{device::Speaker, Event};
use deepseek_code_foundation::speech_text::mostly_chinese;
use deepseek_code_im::calls::{reply::Clauses, Voice};
use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Speech made ahead of what is being heard.
const AHEAD_MS: usize = 10_000;
/// The last words, as a hint to the recognizer.
const SAID: usize = 300;

#[derive(Default)]
struct Code {
    /// Backticks at the end of the text so far.
    ticks: usize,
    /// Within `a name`.
    name: bool,
}

#[derive(Default)]
struct Answer {
    /// Ends with an interruption.
    token: CancellationToken,
    clauses: Option<Clauses>,
    /// All of the text, to tell its language.
    text: String,
    code: Code,
    /// The user talked over it, so the rest of it stays silent.
    muted: bool,
    said: String,
}

pub struct Mouth {
    voice: Arc<dyn Voice>,
    speaker: Arc<Speaker>,
    answer: Mutex<Answer>,
    queue: mpsc::UnboundedSender<(String, CancellationToken)>,
    runtime: tokio::runtime::Handle,
}

impl Mouth {
    /// Also returns the task that speaks.
    pub(crate) fn new(
        voice: Arc<dyn Voice>,
        speaker: Arc<Speaker>,
        events: mpsc::UnboundedSender<Event>,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let (queue, clauses) = mpsc::unbounded_channel();
        let task = tokio::spawn(speak(voice.clone(), speaker.clone(), clauses, events));
        let mouth = Self {
            voice,
            speaker,
            answer: Mutex::default(),
            queue,
            runtime: tokio::runtime::Handle::current(),
        };
        (mouth, task)
    }

    fn answer(&self) -> MutexGuard<'_, Answer> {
        self.answer.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn say(&self, answer: &mut Answer, clauses: Vec<String>) {
        for clause in clauses {
            if answer.muted {
                continue;
            }
            answer.said.push_str(&clause);
            answer.said.push(' ');
            let extra = answer.said.chars().count().saturating_sub(SAID);
            answer.said = answer.said.chars().skip(extra).collect();
            let _ = self.queue.send((clause, answer.token.clone()));
        }
    }

    /// More of the answer. The terminal draws on a thread of its own, and a voice
    /// may open its connection here.
    pub fn text(&self, delta: &str) {
        let _runtime = self.runtime.enter();
        let answer = &mut *self.answer();
        let delta = names(&mut answer.code, delta);
        answer.text.push_str(&delta);
        let zh = mostly_chinese(&answer.text);
        let clauses = answer
            .clauses
            .get_or_insert_with(|| Clauses::new(self.voice.pieces()))
            .push(&delta, zh);
        self.say(answer, clauses);
    }

    /// The model stopped writing to use a tool, or the answer is complete.
    pub fn pause(&self) {
        let answer = &mut *self.answer();
        if let Some(mut clauses) = answer.clauses.take() {
            let rest = clauses.push("\n", mostly_chinese(&answer.text));
            self.say(answer, rest);
        }
        answer.code = Code::default();
    }

    /// What comes next answers something new.
    pub fn next(&self) {
        self.pause();
        let answer = &mut *self.answer();
        answer.muted = false;
        answer.text.clear();
    }

    /// Falls silent, also for the rest of an answer that is being written.
    pub fn interrupt(&self) {
        let answer = &mut *self.answer();
        std::mem::take(&mut answer.token).cancel();
        answer.muted = answer.clauses.is_some();
        self.speaker.clear();
    }

    /// It was no interruption after all.
    pub(crate) fn resume(&self) {
        self.answer().muted = false;
    }

    pub fn speaking(&self) -> bool {
        self.speaker.queued_ms() > 0
    }

    pub(crate) fn said(&self) -> String {
        self.answer().said.trim().to_owned()
    }
}

/// Keeps the names in `code`, and only the marks of whole blocks, which are
/// not read aloud. A dot in a name is said, as main.rs would pass for a link.
fn names(code: &mut Code, delta: &str) -> String {
    let mut text = String::new();
    for c in delta.chars() {
        if c == '`' {
            code.ticks += 1;
            if code.ticks == 3 {
                text.push('`');
            }
            continue;
        }
        if std::mem::take(&mut code.ticks) == 1 {
            code.name = !code.name;
        }
        if code.name && c == '.' {
            text.push_str(" dot ");
        } else {
            text.push(c);
        }
    }
    text
}

async fn speak(
    voice: Arc<dyn Voice>,
    speaker: Arc<Speaker>,
    mut clauses: mpsc::UnboundedReceiver<(String, CancellationToken)>,
    events: mpsc::UnboundedSender<Event>,
) {
    while let Some((text, token)) = clauses.recv().await {
        if token.is_cancelled() {
            continue;
        }
        let language = if mostly_chinese(&text) { "zh" } else { "en" };
        let (output, mut frames) = mpsc::channel(50);
        let make = async {
            let output = output;
            voice.speak(&text, language, &output, &token).await
        };
        let play = async {
            while let Some(pcm) = frames.recv().await {
                while speaker.queued_ms() > AHEAD_MS && !token.is_cancelled() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                if token.is_cancelled() {
                    break;
                }
                speaker.push(&pcm)?;
            }
            anyhow::Ok(())
        };
        let (made, played) = tokio::join!(make, play);
        if token.is_cancelled() {
            // A frame may have slipped in beside the interruption.
            speaker.clear();
        } else if let Err(e) = made.and(played) {
            let _ = events.send(Event::Problem(format!(
                "An answer was not read aloud: {e:#}"
            )));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use deepseek_code_im::calls::reply::Pieces;

    /// Says 100 ms for each clause and keeps its text.
    #[derive(Default)]
    struct Tone(Mutex<Vec<String>>);

    #[async_trait]
    impl Voice for Tone {
        fn pieces(&self) -> Pieces {
            tokio::spawn(async {});
            Pieces::default()
        }

        async fn speak(
            &self,
            text: &str,
            language: &str,
            output: &mpsc::Sender<Vec<i16>>,
            _: &CancellationToken,
        ) -> anyhow::Result<()> {
            self.0.lock().unwrap().push(format!("{language}: {text}"));
            output.send(vec![8000; 2400]).await?;
            Ok(())
        }
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    fn mouth() -> (Mouth, Arc<Tone>) {
        let voice = Arc::new(Tone::default());
        let (events, _) = mpsc::unbounded_channel();
        let (mouth, _) = Mouth::new(voice.clone(), Arc::default(), events);
        (mouth, voice)
    }

    #[tokio::test]
    async fn an_answer_is_read_without_its_code() {
        let (mouth, voice) = mouth();
        for delta in [
            "I changed `mai",
            "n.rs`. Run this",
            ":\n``",
            "`sh\ncargo test\n```\nIt pass",
            "es now.",
        ] {
            mouth.text(delta);
        }
        mouth.next();
        mouth.text("改好了。");
        settle().await;
        assert_eq!(
            *voice.0.lock().unwrap(),
            [
                "en: I changed main dot rs.",
                "en: Run this:",
                "en: It passes now.",
                "zh: 改好了。"
            ]
        );
        assert!(mouth.speaking());
        assert!(
            mouth.said().ends_with("It passes now. 改好了。"),
            "{}",
            mouth.said()
        );
    }

    #[tokio::test]
    async fn an_answer_may_come_from_any_thread() {
        let (mouth, voice) = mouth();
        let mouth = Arc::new(mouth);
        let drawing = mouth.clone();
        std::thread::spawn(move || {
            drawing.text("Five things. ");
            drawing.next();
        })
        .join()
        .unwrap();
        settle().await;
        assert_eq!(*voice.0.lock().unwrap(), ["en: Five things."]);
    }

    #[tokio::test]
    async fn an_interrupted_answer_stays_silent_until_the_next_one() {
        let (mouth, voice) = mouth();
        mouth.text("First. And ");
        settle().await;
        mouth.interrupt();
        assert!(!mouth.speaking());
        mouth.text("more. Still more. ");
        mouth.next();
        mouth.text("Second. ");
        settle().await;
        assert_eq!(*voice.0.lock().unwrap(), ["en: First.", "en: Second."]);

        // After the last word was written, the next answer is not the same one.
        mouth.pause();
        mouth.interrupt();
        mouth.text("Third. ");
        // A noise that had no words in it.
        mouth.interrupt();
        mouth.resume();
        mouth.text("Fourth. ");
        settle().await;
        assert_eq!(voice.0.lock().unwrap()[2..], ["en: Fourth."]);
    }
}
