//! The voice and the recognition that a line is set to. Both are local unless
//! the line says otherwise, and local again when a service fails.
use crate::{
    online::Voices,
    speech::{play, Downsample, Factory, Framer, Listener, Local, Playback, Speech},
    Line,
};
use anyhow::Result;
use async_trait::async_trait;
use deepseek_code_asr::PhoneEvent;
use deepseek_code_foundation::speech_text::mostly_chinese;
use deepseek_code_im::calls::{reply::Pieces, Recognition, Voice, VoiceEngine};
use deepseek_code_speech_services::{recognize, Hints, SpeechService};
use std::{collections::VecDeque, sync::Arc};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

type Service = Arc<dyn SpeechService>;
/// Speech on its way from the voice to the telephone, in frames.
const HANDOVER: usize = 10;

pub struct Chosen {
    local: Local,
    voices: Arc<Voices>,
    services: Vec<(Recognition, Service)>,
}

impl Chosen {
    pub fn new(local: Local, voices: Arc<Voices>, services: Vec<(Recognition, Service)>) -> Self {
        Self {
            local,
            voices,
            services,
        }
    }

    fn recognizer(&self, line: &Line) -> Option<Service> {
        let (_, service) = self.services.iter().find(|(s, _)| *s == line.recognition)?;
        if !service.ready() {
            eprintln!(
                "[phone] no {} API key; recognizing speech on this computer",
                service.name()
            );
            return None;
        }
        Some(service.clone())
    }

    async fn voice(&self, line: &Line) -> Option<Arc<dyn Voice>> {
        let voice = self.voices.open(line.voice.as_deref()?, 1.0).await;
        voice
            .inspect_err(|e| eprintln!("[phone] using the usual voice: {e}"))
            .ok()
    }
}

#[async_trait]
impl Factory for Chosen {
    async fn prepare(&self, line: &Line) -> Result<Arc<dyn Speech>> {
        let (local, voice) = tokio::join!(self.local.prepare(), self.voice(line));
        let (local, recognizer) = (local?, self.recognizer(line));
        if voice.is_none() && recognizer.is_none() {
            return Ok(local);
        }
        Ok(Arc::new(LineSpeech {
            local,
            recognizer,
            voice,
        }))
    }
}

struct LineSpeech {
    /// Also finds the pauses.
    local: Arc<dyn Speech>,
    recognizer: Option<Service>,
    voice: Option<Arc<dyn Voice>>,
}

/// Connects when someone starts to speak.
struct Connecting {
    inner: Box<dyn Listener>,
    service: Service,
}

impl Listener for Connecting {
    fn push(&mut self, pcm: &[i16]) -> Result<Option<PhoneEvent>> {
        let event = self.inner.push(pcm)?;
        if matches!(event, Some(PhoneEvent::Start)) {
            let service = self.service.clone();
            tokio::spawn(async move { service.connect().await });
        }
        Ok(event)
    }
    fn finish(&mut self) -> Option<Vec<f32>> {
        self.inner.finish()
    }
}

#[async_trait]
impl Speech for LineSpeech {
    fn listener(&self) -> Box<dyn Listener> {
        let inner = self.local.listener();
        match self.recognizer.clone() {
            Some(service) => Box::new(Connecting { inner, service }),
            None => inner,
        }
    }

    async fn recognize(&self, audio: Vec<f32>, lang: &str, said: &str) -> Result<String> {
        if let Some(service) = &self.recognizer {
            let zh = lang == "zh";
            let pcm: Vec<_> = audio.iter().map(|s| (s * 32768.) as i16).collect();
            let hints = Hints {
                language: Some(if zh { "zh" } else { "en" }),
                context: said.to_owned(),
            };
            match recognize(service.as_ref(), &pcm, hints).await {
                // Short words are easily taken for the other language.
                Ok(text) if text.is_empty() || mostly_chinese(&text) == zh => return Ok(text),
                Ok(_) => (),
                Err(e) => eprintln!("[phone] online recognition failed: {e}"),
            }
        }
        self.local.recognize(audio, lang, said).await
    }

    fn pieces(&self) -> Pieces {
        let voice = self.voice.as_ref();
        voice.map_or_else(|| self.local.pieces(), |v| v.pieces())
    }

    async fn speak(
        &self,
        text: &str,
        lang: &str,
        output: &mpsc::Sender<Playback>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let Some(voice) = &self.voice else {
            return self.local.speak(text, lang, output, cancel).await;
        };
        let (wide, mut speech) = mpsc::channel(HANDOVER);
        let speak = async {
            let wide = wide;
            voice.speak(text, lang, &wide, cancel).await
        };
        let convert = async {
            let mut framer = Downsample::new();
            while let Some(pcm) = speech.recv().await {
                play(&mut framer.push(pcm).into(), output, cancel).await;
            }
            let mut rest: VecDeque<_> = framer.finish().into();
            play(&mut rest, output, cancel).await;
        };
        let (spoken, ()) = tokio::join!(speak, convert);
        spoken
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use deepseek_code_speech_services::SpeechStream;
    use std::sync::Mutex;

    struct Here;
    #[async_trait]
    impl Speech for Here {
        fn listener(&self) -> Box<dyn Listener> {
            unreachable!()
        }
        async fn recognize(&self, _: Vec<f32>, _: &str, _: &str) -> Result<String> {
            Ok("local".into())
        }
        async fn speak(
            &self,
            _: &str,
            _: &str,
            _: &mpsc::Sender<Playback>,
            _: &CancellationToken,
        ) -> Result<()> {
            bail!("the line has another voice")
        }
    }

    /// Hears the same every time; None is a failure.
    struct Elsewhere(Option<&'static str>, Mutex<Vec<Hints>>);
    #[async_trait]
    impl SpeechService for Elsewhere {
        fn name(&self) -> &'static str {
            "Fixture"
        }
        fn voices(&self) -> &'static [&'static str] {
            &[]
        }
        fn ready(&self) -> bool {
            true
        }
        async fn connect(&self) {}
        async fn recognize(&self, pcm: &[i16], hints: &Hints) -> Result<String> {
            assert_eq!(pcm, [16384]);
            self.1.lock().unwrap().push(hints.clone());
            match self.0 {
                Some(text) => Ok(text.into()),
                None => bail!("no connection"),
            }
        }
        async fn speak(&self, _: &str, _: &str) -> Result<SpeechStream> {
            unreachable!()
        }
    }

    struct Tone;
    #[async_trait]
    impl Voice for Tone {
        async fn speak(
            &self,
            _: &str,
            _: &str,
            output: &mpsc::Sender<Vec<i16>>,
            _: &CancellationToken,
        ) -> Result<()> {
            for _ in 0..50 {
                output.send(vec![8000; 480]).await?;
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn online_recognition_falls_back_to_this_computer() {
        for (heard, lang, expected) in [
            (Some("Honolulu."), "en", "Honolulu."),
            (Some("檀香山。"), "zh", "檀香山。"),
            (Some(""), "zh", ""),
            // The other language, or no answer at all.
            (Some("下午有"), "en", "local"),
            (Some("How."), "zh", "local"),
            (None, "en", "local"),
        ] {
            let service = Arc::new(Elsewhere(heard, Mutex::default()));
            let speech = LineSpeech {
                local: Arc::new(Here),
                recognizer: Some(service.clone()),
                voice: None,
            };
            let text = speech.recognize(vec![0.5], lang, "Which city?").await;
            assert_eq!(text.unwrap(), expected, "{heard:?}");
            let hints = service.1.lock().unwrap();
            assert_eq!(hints.len(), 1);
            assert_eq!(hints[0].language, Some(lang));
            assert_eq!(hints[0].context, "Which city?");
        }
    }

    #[tokio::test]
    async fn another_voice_arrives_as_telephone_audio() {
        let speech = LineSpeech {
            local: Arc::new(Here),
            recognizer: None,
            voice: Some(Arc::new(Tone)),
        };
        let heard = speech.recognize(vec![0.5], "en", "").await.unwrap();
        assert_eq!(heard, "local");
        let (output, mut played) = mpsc::channel(500);
        let cancel = CancellationToken::new();
        speech.speak("Hi.", "en", &output, &cancel).await.unwrap();
        drop(output);
        let mut frames = vec![];
        while let Some(Playback::Samples(frame)) = played.recv().await {
            frames.push(frame);
        }
        // One second, and a padded frame at most.
        assert!((50..=51).contains(&frames.len()), "{}", frames.len());
        assert!(frames[25].iter().all(|s| (7900..8100).contains(s)));
    }

    fn line(voice: &str, recognition: &str) -> Line {
        serde_json::from_value(serde_json::json!({
            "number": "5550100", "project": "/", "server": "pbx.invalid", "port": 5061,
            "protocol": "tls", "username": "desk", "password": "fixture", "callers": [],
            "anyone": false, "outbound": true, "record": true, "language": "en", "notice": "",
            "max_seconds": 900, "silence_seconds": 45, "voice": voice, "recognition": recognition,
        }))
        .unwrap()
    }

    #[test]
    fn callers_are_told_who_gets_their_speech() {
        use crate::reply::disclosure;
        let mut line = line("marin", "openai");
        line.validate().unwrap();
        assert!(disclosure(&line).ends_with("Your speech is sent to OpenAI for transcription."));
        line.language = "zh".into();
        assert!(disclosure(&line).contains("发送给 OpenAI"));
        line.recognition = Recognition::Local;
        assert!(!disclosure(&line).contains("OpenAI"));
        line.voice = Some("nobody".into());
        assert!(line.validate().is_err());
    }

    /// Speaks and hears its own telephone audio with DCL_TEST_DEEPSEEK_KEY or
    /// DCL_TEST_OPENAI_KEY.
    #[tokio::test]
    #[ignore = "uses paid services and DCL_PHONE_TEST_VOICE"]
    async fn a_line_hears_what_it_says() -> Result<()> {
        use deepseek_code_speech_services::{DeepSeek, OpenAi};
        use std::time::Instant;
        let key = |name: &'static str| move || std::env::var(name).ok();
        let services: Vec<(Recognition, Service)> = vec![
            (
                Recognition::DeepSeek,
                Arc::new(DeepSeek::new(key("DCL_TEST_DEEPSEEK_KEY"))),
            ),
            (
                Recognition::OpenAi,
                Arc::new(OpenAi::new(key("DCL_TEST_OPENAI_KEY"))),
            ),
        ];
        let local = Local::new(std::env::var("DCL_PHONE_TEST_VOICE")?.into());
        let voices = services.iter().map(|(_, s)| s.clone()).collect();
        let voices = Arc::new(Voices::new(local.clone(), voices));
        let chosen = Chosen::new(local, voices, services.clone());
        for (setting, service) in services.iter().filter(|(_, s)| s.ready()) {
            let setting = format!("{setting:?}").to_lowercase();
            let speech = chosen.prepare(&line(service.voices()[0], &setting)).await?;
            let (output, mut played) = mpsc::channel(500);
            let (begun, cancel) = (Instant::now(), CancellationToken::new());
            let text = "The blue table costs forty dollars.";
            speech.speak(text, "en", &output, &cancel).await?;
            drop(output);
            let spoken = begun.elapsed();
            let mut audio = vec![];
            let mut wide = deepseek_code_im::calls::Doubler::default();
            while let Some(Playback::Samples(frame)) = played.recv().await {
                audio.extend(wide.push(&frame).iter().map(|&s| f32::from(s) / 32768.));
            }
            let (seconds, begun) = (audio.len() as f32 / 16_000., Instant::now());
            let heard = speech.recognize(audio, "en", "").await?;
            println!(
                "{setting}: {seconds:.1} s in {spoken:?}, heard in {:?}: {heard}",
                begun.elapsed()
            );
            assert!(heard.contains("blue table"));
        }
        Ok(())
    }
}
