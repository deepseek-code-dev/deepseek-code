//! The model is shared, but a TinySession is neither shared nor Send.
use super::{Phase, Recognition, Segment, Speaker, Transcriber, Transcription};
use crate::i18n::t;
use crate::{ImError, ImResult};
use async_trait::async_trait;
use deepseek_code_asr::{recites, Remote, StreamEvent, TinyAsr};
use deepseek_code_speech_services::{Hints, SpeechService};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::{mpsc, OnceCell};

/// 30 s of 20 ms packets, so a slow final does not end the transcript.
const QUEUE: usize = 1500;

fn install() -> &'static str {
    t("The TinyASR model is missing or damaged on this computer; run dcl voice-config local --model tinyasr and try again.", "本机 TinyASR 模型未安装或校验失败，请运行 dcl voice-config local --model tinyasr 后重试。")
}

type Service = Arc<dyn SpeechService>;

pub struct LocalTranscriber {
    directory: PathBuf,
    language: Option<String>,
    models: OnceCell<Arc<TinyAsr>>,
    services: Vec<(Recognition, Service)>,
    /// As set when the last call began.
    online: Mutex<Option<Service>>,
    context: Arc<Mutex<String>>,
}

/// Where this computer is, by its time zone. Names nearby are the ones that
/// are hardest to recognize.
fn place() -> String {
    let zone = iana_time_zone::get_timezone().unwrap_or_default();
    match zone.rsplit_once('/') {
        Some((area, city)) if area != "Etc" => city.replace('_', " "),
        _ => String::new(),
    }
}

impl LocalTranscriber {
    pub fn new(directory: PathBuf, language: Option<String>) -> Self {
        Self {
            directory,
            language,
            models: OnceCell::new(),
            services: vec![],
            online: Mutex::default(),
            context: Arc::default(),
        }
    }

    /// Lets calls use it for the final text, if their settings say so.
    pub fn with_service(mut self, setting: Recognition, service: Service) -> Self {
        self.services.push((setting, service));
        self
    }
}

#[async_trait]
impl Transcriber for LocalTranscriber {
    async fn prepare(&self, wanted: Recognition) -> Result<Option<&'static str>, &'static str> {
        let service = self.services.iter().find(|(s, _)| *s == wanted);
        let service = service.map(|(_, service)| service.clone());
        if service.as_ref().is_some_and(|s| !s.ready()) {
            return Err(t(
                "No API key is set up for the chosen speech recognition; add one, or run dcl im voice --recognition local.",
                "没有为所选的语音识别配置 API 密钥，请先配置，或运行 dcl im voice --recognition local。",
            ));
        }
        let name = service.as_ref().map(|s| s.name());
        *self.online.lock().unwrap_or_else(|e| e.into_inner()) = service;
        self.said("");
        self.models
            .get_or_try_init(|| async {
                let dir = self.directory.clone();
                tokio::task::spawn_blocking(move || TinyAsr::load(&dir))
                    .await
                    .map_err(|_| install())?
                    .map(Arc::new)
                    .map_err(|_| install())
            })
            .await
            .map(|_| name)
    }

    fn said(&self, text: &str) {
        const LONGEST: usize = 300;
        let skip = text.chars().count().saturating_sub(LONGEST);
        let text: String = text.chars().skip(skip).collect();
        let context = format!("{text} {}", place()).trim().to_owned();
        *self.context.lock().unwrap_or_else(|e| e.into_inner()) = context;
    }

    fn open(&self, speaker: &Speaker) -> ImResult<Box<dyn Transcription>> {
        let models = self.models.get().ok_or(ImError::Unsupported)?.clone();
        let (input, mut audio) = mpsc::channel::<(u64, Vec<i16>)>(QUEUE);
        let language = self.language.clone();
        let history = speaker.memory();
        let (output, results) = mpsc::channel(64);
        let service = self.online.lock().unwrap_or_else(|e| e.into_inner());
        let service = service.clone();
        let runtime = tokio::runtime::Handle::current();
        let connect = service.clone().map(|service| (service, runtime.clone()));
        let context = self.context.clone();
        let remote = service.map(|service| -> Remote {
            let reads_context = service.reads_context();
            let said = context.clone();
            let text = move |audio: &[f32], language| {
                let pcm: Vec<_> = audio.iter().map(|s| (s * 32768.) as i16).collect();
                let context = said.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let mut hints = Hints { language, context };
                let text = runtime.block_on(async {
                    let text = service.recognize(&pcm, &hints).await?;
                    if !recites(&text, &hints.context) {
                        return Ok(text);
                    }
                    hints.context.clear();
                    service.recognize(&pcm, &hints).await
                });
                let text: anyhow::Result<String> = text;
                text.inspect_err(|e| eprintln!("[IM Call] online recognition failed: {e}"))
                    .ok()
            };
            Remote {
                text: Arc::new(text),
                reads_context,
            }
        });
        // Keep the non-Send session on one blocking worker. The runtime tracks
        // it through shutdown even if a timed-out stream is dropped mid-decode.
        let task = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let mut session = models
                .resume(language.as_deref(), history)?
                .with_remote(remote)
                .with_context(context);
            let mut text = Utterance::default();
            while let Some((at, samples)) = audio.blocking_recv() {
                if output.is_closed() {
                    return Ok(());
                }
                let pcm: Vec<_> = samples.iter().map(|&s| s as f32 / 32768.).collect();
                text.origin.get_or_insert(at);
                let events = session.push(&pcm)?;
                if let Some((service, runtime)) = &connect {
                    if events.iter().any(|e| matches!(e, StreamEvent::Speaking)) {
                        let service = service.clone();
                        runtime.spawn(async move { service.connect().await });
                    }
                }
                let lines = text.update(events, at + pcm.len() as u64 / 16);
                if !lines.is_empty() && output.blocking_send(lines).is_err() {
                    return Ok(());
                }
            }
            if !output.is_closed() {
                let lines = text.update(session.finish()?, text.end);
                let _ = output.blocking_send(lines);
            }
            Ok(())
        });
        Ok(Box::new(Worker {
            input: Some(input),
            results,
            task,
        }))
    }
}

struct Worker {
    input: Option<mpsc::Sender<(u64, Vec<i16>)>>,
    results: mpsc::Receiver<Vec<Segment>>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn failed() -> ImError {
    ImError::Transport("local transcription stalled or stopped".into())
}

#[async_trait]
impl Transcription for Worker {
    fn push(&mut self, at_ms: u64, pcm: &[i16]) -> ImResult<Vec<Segment>> {
        let ready = self.poll()?;
        self.input
            .as_ref()
            .ok_or_else(failed)?
            .try_send((at_ms, pcm.to_vec()))
            .map_err(|_| failed())?;
        Ok(ready)
    }

    fn poll(&mut self) -> ImResult<Vec<Segment>> {
        let mut ready = vec![];
        loop {
            match self.results.try_recv() {
                Ok(lines) => ready.extend(lines),
                Err(mpsc::error::TryRecvError::Empty) => return Ok(ready),
                _ => return Err(failed()),
            }
        }
    }

    async fn finish(&mut self) -> ImResult<Vec<Segment>> {
        self.input.take();
        let mut ready = vec![];
        while let Some(lines) = self.results.recv().await {
            ready.extend(lines);
        }
        (&mut self.task)
            .await
            .map_err(|_| failed())?
            .map_err(|_| failed())?;
        Ok(ready)
    }

    fn cancel(&mut self) {
        // Unblock both blocking_send and blocking_recv. An in-flight native
        // inference returns cooperatively; queued tasks need not start at all.
        self.results.close();
        self.input.take();
        self.task.abort();
    }
}

#[derive(Default)]
struct Utterance {
    origin: Option<u64>,
    start: u64,
    end: u64,
    id: u64,
    committed: String,
    suffix: String,
}

impl Utterance {
    fn segment(&self, phase: Phase, text: String, end_ms: u64) -> Segment {
        Segment {
            id: self.id.to_string(),
            start_ms: self.start.max(self.origin.unwrap_or(0)),
            end_ms,
            phase,
            text,
        }
    }

    // Commit appends immutable words, Partial replaces only the suffix. Publish
    // one final per utterance, timed against the call rather than wall-clock ASR.
    fn update(&mut self, events: Vec<StreamEvent>, end: u64) -> Vec<Segment> {
        self.end = end;
        let mut changed = false;
        let mut lines = vec![];
        for event in events {
            match event {
                StreamEvent::Speaking => {
                    lines.push(self.segment(Phase::Speaking, String::new(), end));
                }
                StreamEvent::Commit(words) => {
                    self.committed.push_str(&words);
                    changed = true;
                }
                StreamEvent::Partial(words) => {
                    self.suffix = words;
                    changed = true;
                }
                StreamEvent::Eou { at, .. } => {
                    let until = self.origin.unwrap_or(0) + (at * 1000.).round() as u64;
                    let text = std::mem::take(&mut self.committed);
                    if !text.trim().is_empty() {
                        lines.push(self.segment(Phase::Final, text, until));
                    }
                    lines.push(self.segment(Phase::SpeechEnd, String::new(), until));
                    self.suffix.clear();
                    self.id += 1;
                    self.start = until;
                    changed = false;
                }
            }
        }
        if changed {
            let text = format!("{}{}", self.committed, self.suffix);
            lines.push(self.segment(Phase::Partial, text, end));
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepseek_code_speech_services::{DeepSeek, OpenAi};

    /// DCL_TEST_VOICE is the model directory, DCL_TEST_WAV 16 kHz mono speech,
    /// and DCL_TEST_SAID what it answers. Plays in real time.
    #[tokio::test]
    #[ignore = "uses paid services with DCL_TEST_DEEPSEEK_KEY or DCL_TEST_OPENAI_KEY"]
    async fn online_finals_replace_local_ones() {
        let var = |name: &str| std::env::var(name).unwrap();
        let wav = hound::WavReader::open(var("DCL_TEST_WAV")).unwrap();
        let mut pcm: Vec<i16> = wav.into_samples().map(Result::unwrap).collect();
        pcm.resize(pcm.len() + 16_000, 0);
        let key = |name: &'static str| move || std::env::var(name).ok();
        let deepseek = Arc::new(DeepSeek::new(key("DCL_TEST_DEEPSEEK_KEY")));
        let openai = Arc::new(OpenAi::new(key("DCL_TEST_OPENAI_KEY")));
        let asr = LocalTranscriber::new(var("DCL_TEST_VOICE").into(), None)
            .with_service(Recognition::DeepSeek, deepseek)
            .with_service(Recognition::OpenAi, openai);
        for wanted in [
            Recognition::Local,
            Recognition::DeepSeek,
            Recognition::OpenAi,
        ] {
            if asr.prepare(wanted).await.is_err() {
                println!("{wanted:?}: no key");
                continue;
            }
            let mut stream = asr.open(&Speaker::default()).unwrap();
            asr.said(&std::env::var("DCL_TEST_SAID").unwrap_or_default());
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(20));
            let mut finals = 0;
            let mut show = |lines: Vec<Segment>, now: u64| {
                for line in lines.iter().filter(|l| l.phase == Phase::Final) {
                    finals += 1;
                    let (end, text) = (line.end_ms, &line.text);
                    println!("{wanted:?} turn until {end}, text at {now} ms: {text}");
                }
            };
            for (i, part) in pcm.chunks(320).enumerate() {
                tick.tick().await;
                let now = i as u64 * 20;
                show(stream.push(now, part).unwrap(), now);
            }
            show(stream.finish().await.unwrap(), pcm.len() as u64 / 16);
            assert!(finals > 0);
        }
    }
}
