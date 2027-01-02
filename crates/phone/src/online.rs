//! Voices of online services.
use crate::speech::{self, output_len, play, Framer, Local, Paced};
use anyhow::{ensure, Result};
use async_trait::async_trait;
use deepseek_code_im::calls::reply::{plain, Pieces, NOTICES, UNHEARD};
use deepseek_code_im::calls::{CallVoice, Voice, VoiceEngine};
use deepseek_code_im::i18n::t;
use deepseek_code_speech_services::{SpeechService, DEEPSEEK_VOICES, OPENAI_VOICES};
use futures::{stream, StreamExt, TryStreamExt};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, OnceLock},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Sound ready before playing, in frames.
const HOLD: usize = 8;
/// These voices pause naturally, so only cut what is longer than that.
const PAUSE_MS: usize = 450;

pub fn all_voices() -> Vec<&'static str> {
    let online = DEEPSEEK_VOICES.into_iter().chain(OPENAI_VOICES);
    speech::VOICES.into_iter().chain(online).collect()
}

/// The services need about a second for any sentence. These are made when a call
/// begins, so that an answer can start with one of them without that wait.
const OPENERS: [&str; 24] = [
    "Sure",
    "Okay",
    "Yes",
    "No",
    "Well",
    "Right",
    "Got it",
    "Hi",
    "Thanks",
    "Sorry",
    "Hmm",
    "Good question",
    "Goodbye",
    "Let me see",
    "好的",
    "是的",
    "不是",
    "嗯",
    "明白了",
    "你好",
    "谢谢",
    "抱歉",
    "再见",
    "我想想",
];

/// Speech by [`plain`] text.
type Phrases = HashMap<String, Vec<Vec<i16>>>;
type Prepared = Arc<OnceLock<Phrases>>;

type Service = Arc<dyn SpeechService>;

/// The voices of this computer and of online services.
pub struct Voices {
    local: Local,
    services: Vec<Service>,
    /// By voice and percent of its speed.
    prepared: Mutex<HashMap<(String, u32), Prepared>>,
}

impl Voices {
    pub fn new(local: Local, services: Vec<Service>) -> Self {
        Self {
            local,
            services,
            prepared: Mutex::default(),
        }
    }

    fn service(&self, voice: &str) -> Option<&Service> {
        self.services.iter().find(|s| s.voices().contains(&voice))
    }

    fn online(&self, service: &Service, voice: &str, speed: f32) -> Online {
        let key = (voice.to_owned(), (speed * 100.0) as u32);
        let mut prepared = self.prepared.lock().unwrap_or_else(|e| e.into_inner());
        Online {
            local: self.local.clone(),
            service: service.clone(),
            voice: voice.to_owned(),
            speed,
            prepared: prepared.entry(key).or_default().clone(),
        }
    }
}

#[async_trait]
impl VoiceEngine for Voices {
    async fn open(
        &self,
        voice: &str,
        speed: f32,
    ) -> std::result::Result<Arc<dyn Voice>, &'static str> {
        let Some(service) = self.service(voice) else {
            return self.local.open(voice, speed).await;
        };
        if !service.ready() {
            return Err(t(
                "No API key is set up for this voice.",
                "没有为此声音配置 API 密钥。",
            ));
        }
        let voice = Arc::new(self.online(service, voice, speed));
        let online = voice.clone();
        tokio::spawn(async move {
            if let Err(e) = online.prepare().await {
                eprintln!("[IM Call] could not prepare short phrases: {e}");
            }
        });
        Ok(voice)
    }
}

struct Online {
    local: Local,
    service: Service,
    voice: String,
    speed: f32,
    prepared: Prepared,
}

impl Online {
    /// All or nothing: a phrase that is missing would take longer, not less.
    async fn prepare(&self) -> Result<()> {
        if self.prepared.get().is_some() {
            return Ok(());
        }
        let mut phrases: Vec<String> = NOTICES
            .concat()
            .into_iter()
            .chain(UNHEARD)
            .map(str::to_owned)
            .collect();
        for opener in OPENERS {
            let end = if opener.is_ascii() { '.' } else { '。' };
            phrases.push(format!("{opener}{end}"));
        }
        let made: Phrases = stream::iter(phrases)
            .map(|text| async move {
                let mut framer = Paced::new(self.speed, PAUSE_MS);
                let mut frames = vec![];
                let mut parts = self.service.speak(&text, &self.voice).await?;
                while let Some(part) = parts.next().await {
                    frames.extend(framer.push(part?));
                }
                ensure!(!frames.is_empty(), "no speech");
                frames.extend(framer.finish());
                anyhow::Ok((plain(&text), frames))
            })
            .buffer_unordered(14)
            .try_collect()
            .await?;
        let _ = self.prepared.set(made);
        Ok(())
    }

    /// `heard` is set once any of the sentence was handed over.
    async fn stream(
        &self,
        text: &str,
        output: &mpsc::Sender<Vec<i16>>,
        cancel: &CancellationToken,
        heard: &mut bool,
    ) -> Result<()> {
        let mut framer = Paced::new(self.speed, PAUSE_MS);
        let mut ready = VecDeque::new();
        let mut parts = self.service.speak(text, &self.voice).await?;
        let mut samples = 0;
        while let Some(part) = parts.next().await {
            let part = part?;
            samples += part.len();
            ready.extend(framer.push(part));
            if *heard || ready.len() + output_len(output) >= HOLD {
                *heard |= !ready.is_empty();
                play(&mut ready, output, cancel).await;
            }
        }
        ensure!(samples > 0, "no speech");
        ready.extend(framer.finish());
        *heard = true;
        play(&mut ready, output, cancel).await;
        Ok(())
    }
}

#[async_trait]
impl Voice for Online {
    fn pieces(&self) -> Pieces {
        // The model is only now asked, so its first sentence finds a connection.
        let service = self.service.clone();
        tokio::spawn(async move { service.connect().await });
        let ready = self.prepared.get().is_some();
        Pieces {
            whole: true,
            openers: if ready { &OPENERS } else { &[] },
        }
    }

    async fn speak(
        &self,
        text: &str,
        language: &str,
        output: &mpsc::Sender<Vec<i16>>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let phrase = self.prepared.get().and_then(|p| p.get(&plain(text)));
        if let Some(phrase) = phrase {
            play(&mut phrase.iter().cloned().collect(), output, cancel).await;
            return Ok(());
        }
        for _ in 0..2 {
            let mut heard = false;
            let spoken = tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                spoken = self.stream(text, output, cancel, &mut heard) => spoken,
            };
            match spoken {
                Ok(()) => return Ok(()),
                Err(e) if heard => return Err(e),
                Err(e) => eprintln!("[IM Call] online speech failed: {e}"),
            }
        }
        // Another voice is better than silence.
        let usual = CallVoice::default();
        let local = self.local.open(&usual.voice, usual.speed).await;
        let local = local.map_err(anyhow::Error::msg)?;
        local.speak(text, language, output, cancel).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepseek_code_speech_services::{DeepSeek, OpenAi};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Answers each request with the next of these.
    async fn service(answers: Vec<Vec<u8>>) -> Vec<Service> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            for answer in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let _ = socket.read(&mut request).await;
                socket.write_all(&answer).await.unwrap();
            }
        });
        vec![Arc::new(DeepSeek::at(&base, || Some("key".into())))]
    }

    fn answer(claimed: usize, samples: usize) -> Vec<u8> {
        let head =
            format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {claimed}\r\n\r\n");
        let loud = std::iter::repeat_n(8000i16.to_le_bytes(), samples).flatten();
        head.into_bytes().into_iter().chain(loud).collect()
    }

    async fn speak(answers: Vec<Vec<u8>>) -> (Result<()>, usize) {
        let missing = Local::new("/nonexistent".into());
        let voices = Voices::new(missing, service(answers).await);
        let voice = voices.online(voices.service("stella").unwrap(), "stella", 1.0);
        let (output, mut played) = mpsc::channel(500);
        let cancel = CancellationToken::new();
        let result = voice.speak("Hello there.", "en", &output, &cancel).await;
        drop(output);
        let mut frames = 0;
        while played.recv().await.is_some() {
            frames += 1;
        }
        (result, frames)
    }

    #[tokio::test]
    async fn retries_before_any_sound_but_never_repeats_what_was_heard() {
        let busy = b"HTTP/1.1 503 Busy\r\nconnection: close\r\ncontent-length: 0\r\n\r\n".to_vec();
        let (result, frames) = speak(vec![busy.clone(), answer(48_000, 24_000)]).await;
        result.unwrap();
        assert_eq!(frames, 50);
        // Cut off in the middle.
        let (result, frames) = speak(vec![answer(96_000, 24_000), answer(48_000, 24_000)]).await;
        assert!(result.is_err());
        assert!(frames <= 50);
        // No local voice to fall back to here.
        let (result, frames) = speak(vec![busy.clone(), busy]).await;
        assert!(result.is_err());
        assert_eq!(frames, 0);
    }

    #[tokio::test]
    async fn prepared_phrases_need_no_service() {
        let all = OPENERS.len() + NOTICES.len() * 2 + UNHEARD.len();
        let answers = vec![answer(24_000, 12_000); all];
        let voices = Voices::new(Local::new("/nonexistent".into()), service(answers).await);
        let voice = voices.online(voices.service("stella").unwrap(), "stella", 1.0);
        voice.prepare().await.unwrap();
        // A later call in the same voice has them too; another speed does not.
        let voice = voices.online(voices.service("stella").unwrap(), "stella", 1.0);
        assert_eq!(voice.pieces().openers, OPENERS);
        assert!(voices
            .online(voices.service("stella").unwrap(), "stella", 1.2)
            .pieces()
            .openers
            .is_empty());
        let (output, mut played) = mpsc::channel(500);
        for text in ["Sure,", "好的，", "One moment, please."] {
            let cancel = CancellationToken::new();
            voice.speak(text, "en", &output, &cancel).await.unwrap();
        }
        drop(output);
        let mut frames = 0;
        while played.recv().await.is_some() {
            frames += 1;
        }
        assert!(frames >= 60, "{frames}");
    }

    /// With DCL_TEST_DEEPSEEK_KEY or DCL_TEST_OPENAI_KEY, writes what a call
    /// would hear of DCL_TEST_VOICE_NAME.
    #[tokio::test]
    #[ignore = "uses a paid service"]
    async fn speaks_an_answer_without_gaps() -> Result<()> {
        use tokio::time::{interval, Duration, Instant};
        let key = |name: &'static str| move || std::env::var(name).ok();
        let services: Vec<Service> = vec![
            Arc::new(DeepSeek::new(key("DCL_TEST_DEEPSEEK_KEY"))),
            Arc::new(OpenAi::new(key("DCL_TEST_OPENAI_KEY"))),
        ];
        let voices = Voices::new(Local::new("/nonexistent".into()), services);
        let name = std::env::var("DCL_TEST_VOICE_NAME").unwrap_or("stella".into());
        let service = voices.service(&name).unwrap();
        let voice = Arc::new(voices.online(service, &name, 1.0));
        let begun = Instant::now();
        voice.prepare().await?;
        println!("{} phrases in {:?}", OPENERS.len() + 4, begun.elapsed());
        for round in 0..3 {
            let (output, mut played) = mpsc::channel(500);
            let voice = voice.clone();
            let asked = Instant::now();
            tokio::spawn(async move {
                for sentence in [
                    "Sure,",
                    "You decided to meet on Tuesday.",
                    "The blue table costs forty dollars, and the shop closes at six in the evening.",
                    "Nobody has booked a room yet.",
                ] {
                    let cancel = CancellationToken::new();
                    voice.speak(sentence, "en", &output, &cancel).await.unwrap();
                }
            });
            let mut heard = played.recv().await.unwrap();
            let first = asked.elapsed();
            let (mut tick, mut gaps) = (interval(Duration::from_millis(20)), 0);
            loop {
                tick.tick().await;
                match played.try_recv() {
                    Ok(frame) => heard.extend(frame),
                    Err(mpsc::error::TryRecvError::Empty) => gaps += 1,
                    Err(_) => break,
                }
            }
            let seconds = heard.len() as f32 / 24_000.0;
            println!("round {round}: first sound {first:?}, {seconds:.1} s, {gaps} gaps of 20 ms");
            if let Some(path) = std::env::var_os("DCL_PHONE_TEST_OUTPUT") {
                let bytes: Vec<u8> = heard.iter().flat_map(|s| s.to_le_bytes()).collect();
                std::fs::write(path, bytes)?;
            }
        }
        Ok(())
    }
}
