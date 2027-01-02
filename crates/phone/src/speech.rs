use crate::{pace::Tempo, setup, Frame, Line, SAMPLES};
use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use deepseek_code_asr::{PhoneAsr, PhoneEvent, PhoneSession};
use deepseek_code_im::calls::{reply::Pieces, Voice, VoiceEngine, VOICE_FRAME};
use deepseek_code_im::i18n::t;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, LazyLock, Weak},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout},
    sync::{mpsc, Mutex},
    time::{timeout, Duration, Instant},
};
use tokio_util::sync::CancellationToken;

/// The voices of the speech model.
pub const VOICES: [&str; 9] = [
    "aiden", "dylan", "eric", "ono_anna", "ryan", "serena", "sohee", "uncle_fu", "vivian",
];
/// Telephone lines, unless they are set to another.
pub const PHONE_VOICE: &str = "serena";

pub trait Listener: Send {
    fn push(&mut self, pcm: &[i16]) -> Result<Option<PhoneEvent>>;
    fn finish(&mut self) -> Option<Vec<f32>> {
        None
    }
}
impl Listener for PhoneSession {
    fn push(&mut self, pcm: &[i16]) -> Result<Option<PhoneEvent>> {
        self.push(pcm)
    }
    fn finish(&mut self) -> Option<Vec<f32>> {
        self.finish()
    }
}

pub enum Playback {
    Samples(Frame),
    Played(String),
    Token,
    Done,
}

#[async_trait]
pub trait Speech: Send + Sync {
    fn listener(&self) -> Box<dyn Listener>;
    /// `said` is what the speaker was told before.
    async fn recognize(&self, audio: Vec<f32>, lang: &str, said: &str) -> Result<String>;
    /// How it wants the text of an answer. Asked when an answer begins.
    fn pieces(&self) -> Pieces {
        Pieces::default()
    }
    async fn speak(
        &self,
        text: &str,
        lang: &str,
        output: &mpsc::Sender<Playback>,
        cancel: &CancellationToken,
    ) -> Result<()>;
}

#[async_trait]
pub trait Factory: Send + Sync {
    async fn prepare(&self, line: &Line) -> Result<Arc<dyn Speech>>;
}

#[derive(Clone)]
pub struct Local {
    dir: PathBuf,
    cache: Arc<Mutex<Option<(Instant, Arc<Models>)>>>,
    /// One worker for telephone and group calls, for as long as either needs it.
    talker: Arc<Mutex<Weak<Talker>>>,
}
impl Local {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            cache: Arc::default(),
            talker: Arc::default(),
        }
    }

    async fn talker(&self) -> Result<Arc<Talker>> {
        let mut shared = self.talker.lock().await;
        if let Some(talker) = shared.upgrade() {
            return Ok(talker);
        }
        let worker = Worker::open(self.dir.clone()).await.inspect_err(|_| eprintln!("[phone] speech worker unavailable; run dcl phone setup and check executable permissions"))?;
        let talker = Arc::new(Talker {
            worker: Mutex::new(Some(worker)),
            dir: self.dir.clone(),
        });
        *shared = Arc::downgrade(&talker);
        Ok(talker)
    }

    async fn load(&self) -> Result<Arc<dyn Speech>> {
        setup::supported().inspect_err(|e| eprintln!("[phone] {e}"))?;
        let mut cache = self.cache.lock().await;
        if let Some((last, models)) = &mut *cache {
            *last = Instant::now();
            return Ok(models.clone());
        }
        let dir = self.dir.clone();
        let load = tokio::task::spawn_blocking(move || PhoneAsr::load(&dir));
        let (asr, talker) = tokio::join!(load, self.talker());
        let talker = talker?;
        let models = Arc::new(Models {
            asr: Arc::new(asr?.inspect_err(|_| {
                eprintln!("[phone] speech recognition unavailable; run dcl phone setup")
            })?),
            talker,
        });
        *cache = Some((Instant::now(), models.clone()));
        let weak = Arc::downgrade(&self.cache);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let Some(cache) = weak.upgrade() else { break };
                let mut cache = cache.lock().await;
                let Some((last, m)) = &mut *cache else { break };
                if Arc::strong_count(m) > 1 {
                    *last = Instant::now();
                } else if last.elapsed() >= Duration::from_secs(180) {
                    *cache = None;
                    break;
                }
            }
        });
        Ok(models)
    }
}

impl Local {
    pub(crate) async fn prepare(&self) -> Result<Arc<dyn Speech>> {
        // Cancelling the ringing call cannot cancel a blocking ASR load. Let
        // it finish under the cache lock instead of starting another copy.
        let local = self.clone();
        tokio::spawn(async move { local.load().await }).await?
    }
}

struct Models {
    asr: Arc<PhoneAsr>,
    talker: Arc<Talker>,
}

struct Talker {
    worker: Mutex<Option<Worker>>,
    dir: PathBuf,
}

impl Talker {
    async fn speak<F: Framer>(
        &self,
        text: &str,
        lang: &str,
        voice: &str,
        framer: F,
        output: &mpsc::Sender<F::Frame>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut slot =
            tokio::select! { _=cancel.cancelled()=>return Ok(()), s=self.worker.lock()=>s };
        // A timed-out or aborted synthesis must not leave chunks for the next call.
        let mut worker = match slot.take() {
            Some(w) => w,
            None => Worker::open(self.dir.clone()).await?,
        };
        timeout(
            Duration::from_secs(60),
            worker.synthesize(text, lang, voice, framer, output, cancel),
        )
        .await??;
        *slot = Some(worker);
        Ok(())
    }
}

#[async_trait]
impl VoiceEngine for Local {
    async fn open(
        &self,
        voice: &str,
        speed: f32,
    ) -> std::result::Result<Arc<dyn Voice>, &'static str> {
        setup::supported().map_err(|_| {
            t(
                "Local speech does not run on this computer.",
                "本机不支持本地语音合成。",
            )
        })?;
        // Dropping a slow load must not leave the lock and the worker behind.
        let local = self.clone();
        match tokio::spawn(async move { local.talker().await }).await {
            Ok(Ok(talker)) => Ok(Arc::new(GroupVoice {
                talker,
                voice: voice.to_owned(),
                speed,
            })),
            _ => Err(t(
                "Local speech is not installed; run dcl phone setup on the computer running the bot.",
                "尚未安装本地语音，请在运行机器人的电脑上执行 dcl phone setup。",
            )),
        }
    }
}

/// How one call sounds.
struct GroupVoice {
    talker: Arc<Talker>,
    voice: String,
    speed: f32,
}

#[async_trait]
impl Voice for GroupVoice {
    async fn speak(
        &self,
        text: &str,
        language: &str,
        output: &mpsc::Sender<Vec<i16>>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let framer = Paced::new(self.speed, 260);
        self.talker
            .speak(text, language, &self.voice, framer, output, cancel)
            .await
    }
}

#[async_trait]
impl Speech for Models {
    fn listener(&self) -> Box<dyn Listener> {
        Box::new(self.asr.session())
    }
    async fn recognize(&self, audio: Vec<f32>, lang: &str, _: &str) -> Result<String> {
        let asr = self.asr.clone();
        let lang = lang.to_owned();
        tokio::task::spawn_blocking(move || asr.recognize(&audio, &lang)).await?
    }
    async fn speak(
        &self,
        text: &str,
        lang: &str,
        output: &mpsc::Sender<Playback>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        self.talker
            .speak(text, lang, PHONE_VOICE, Downsample::new(), output, cancel)
            .await
    }
}

const TAPS: usize = 121;

/// Low-pass at 3.6 kHz. Plain averaging folds "s" and "t" back as harsh noise.
static FILTER: LazyLock<[f32; TAPS]> = LazyLock::new(|| {
    use std::f32::consts::PI;
    let taps: [f32; TAPS] = std::array::from_fn(|i| {
        let x = i as f32 - (TAPS / 2) as f32;
        let sinc = if x == 0.0 {
            0.3
        } else {
            (0.3 * PI * x).sin() / (PI * x)
        };
        let phase = 2.0 * PI * i as f32 / (TAPS - 1) as f32;
        sinc * (0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos())
    });
    let sum: f32 = taps.iter().sum();
    taps.map(|t| t / sum)
});

/// Cuts 24 kHz speech into 20 ms frames, continuous across chunks.
pub(crate) trait Framer: Send {
    type Frame: Send;
    fn push(&mut self, pcm: Vec<i16>) -> Vec<Self::Frame>;
    /// How much faster than made the speech is played.
    fn speed(&self) -> f32 {
        1.0
    }
    /// The last partial frame, padded with silence.
    fn finish(self) -> Vec<Self::Frame>;
}

/// As the model made it.
#[derive(Default)]
struct Plain(Vec<i16>);
impl Framer for Plain {
    type Frame = Vec<i16>;
    fn push(&mut self, pcm: Vec<i16>) -> Vec<Vec<i16>> {
        self.0.extend(pcm);
        let whole = self.0.len() / VOICE_FRAME * VOICE_FRAME;
        let rest = self.0.split_off(whole);
        let frames = self.0.chunks(VOICE_FRAME).map(<[i16]>::to_vec).collect();
        self.0 = rest;
        frames
    }
    fn finish(mut self) -> Vec<Vec<i16>> {
        if self.0.is_empty() {
            return vec![];
        }
        self.0.resize(VOICE_FRAME, 0);
        vec![self.0]
    }
}

/// For group calls.
pub(crate) struct Paced {
    tempo: Tempo,
    plain: Plain,
}
impl Paced {
    pub fn new(speed: f32, pause_ms: usize) -> Self {
        Self {
            tempo: Tempo::new(speed, pause_ms),
            plain: Plain::default(),
        }
    }
}
impl Framer for Paced {
    type Frame = Vec<i16>;
    fn push(&mut self, pcm: Vec<i16>) -> Vec<Vec<i16>> {
        self.plain.push(self.tempo.push(&pcm))
    }
    fn speed(&self) -> f32 {
        self.tempo.speed()
    }
    fn finish(mut self) -> Vec<Vec<i16>> {
        let mut frames = self.plain.push(self.tempo.finish());
        frames.extend(self.plain.finish());
        frames
    }
}

/// For telephones, at 8 kHz.
pub(crate) struct Downsample {
    pcm: Vec<i16>,
}
impl Downsample {
    pub fn new() -> Self {
        Self {
            pcm: vec![0; TAPS / 2],
        }
    }
}
impl Framer for Downsample {
    type Frame = Playback;
    fn push(&mut self, pcm: Vec<i16>) -> Vec<Playback> {
        self.pcm.extend(pcm);
        let mut frames = Vec::new();
        let mut used = 0;
        while self.pcm.len() >= used + 3 * (SAMPLES - 1) + TAPS {
            frames.push(Playback::Samples(std::array::from_fn(|i| {
                let at = used + 3 * i;
                let sum: f32 = self.pcm[at..at + TAPS]
                    .iter()
                    .zip(FILTER.iter())
                    .map(|(&s, t)| f32::from(s) * t)
                    .sum();
                sum.round() as i16
            })));
            used += 3 * SAMPLES;
        }
        self.pcm.drain(..used);
        frames
    }
    /// Includes the filter's tail.
    fn finish(mut self) -> Vec<Playback> {
        self.push(vec![0; 3 * SAMPLES + TAPS / 2])
    }
}

/// Frames to have ready before speaking starts, so playback never catches up.
/// The first chunks are short and always need some; `pace` is work time per
/// second of speech, measured on this computer.
fn headroom(text: &str, pace: f32) -> usize {
    let seconds: f32 = text
        .chars()
        .map(|c| if c.is_ascii() { 0.075 } else { 0.25 })
        .sum();
    (12.0 + 50.0 * (seconds * (pace - 0.9)).clamp(0.0, 3.0)) as usize
}

struct Worker {
    pace: f32,
    _child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}
impl Worker {
    async fn open(dir: PathBuf) -> Result<Self> {
        let mut cmd = tokio::task::spawn_blocking(move || setup::command(&dir)).await??;
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let input = child.stdin.take().context("speech stdin")?;
        let output = BufReader::new(child.stdout.take().context("speech stdout")?).lines();
        let mut worker = Self {
            pace: 0.9,
            _child: child,
            input,
            output,
        };
        let ready = timeout(Duration::from_secs(30), worker.read()).await??;
        ensure!(
            ready["type"] == "ready"
                && ready["protocol"] == 4
                && ready["model"]["sample_rate"] == 24000,
            "incompatible speech worker"
        );
        Ok(worker)
    }
    async fn read(&mut self) -> Result<Value> {
        let line = self
            .output
            .next_line()
            .await?
            .context("speech worker closed")?;
        Ok(serde_json::from_str(&line)?)
    }
    async fn write(&mut self, request: Value) -> Result<()> {
        self.input
            .write_all(format!("{request}\n").as_bytes())
            .await?;
        Ok(())
    }
    async fn synthesize<F: Framer>(
        &mut self,
        text: &str,
        lang: &str,
        voice: &str,
        mut pcm: F,
        tx: &mpsc::Sender<F::Frame>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let id = uuid::Uuid::new_v4().to_string();
        self.write(json!({"type":"synthesize","id":id,"text":text,"language":lang,"voice":voice,"seed":42})).await?;
        let mut cancelled = false;
        let started = Instant::now();
        let mut samples = 0;
        let mut ready = VecDeque::new();
        // Speech still queued from the previous clause counts as ready.
        let queued = output_len(tx);
        let hold = headroom(text, self.pace * pcm.speed()).saturating_sub(queued);
        let mut playing = hold == 0;
        loop {
            let m = tokio::select! {
                biased;
                _=cancel.cancelled(), if !cancelled=>{
                    self.write(json!({"type":"cancel","id":id})).await?;
                    cancelled=true;
                    continue
                }
                msg=self.read()=>msg?,
            };
            ensure!(m["id"] == id, "unexpected speech id");
            match m["type"].as_str() {
                Some("progress") => (),
                Some("chunk") if cancelled => (),
                Some("chunk") => {
                    let bytes = STANDARD.decode(m["pcm"].as_str().context("missing PCM")?)?;
                    samples += bytes.len() / 2;
                    ready.extend(
                        pcm.push(
                            bytes
                                .chunks_exact(2)
                                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                                .collect(),
                        ),
                    );
                    playing |= ready.len() >= hold;
                    if playing {
                        play(&mut ready, tx, cancel).await;
                    }
                }
                Some("cancelled" | "end") if cancelled => return Ok(()),
                Some("end") if samples > 0 && m["stop"] == "complete" => {
                    // A full queue delays reading, so only an unhindered clause is a measurement.
                    if tx.capacity() > 0 && samples >= 24_000 {
                        let pace = started.elapsed().as_secs_f32() * 24_000.0 / samples as f32;
                        self.pace = pace.min(2.0);
                    }
                    ready.extend(pcm.finish());
                    play(&mut ready, tx, cancel).await;
                    return Ok(());
                }
                _ => bail!("speech synthesis incomplete"),
            }
        }
    }
}

pub(crate) fn output_len<T>(tx: &mpsc::Sender<T>) -> usize {
    tx.max_capacity() - tx.capacity()
}

pub(crate) async fn play<T>(
    frames: &mut VecDeque<T>,
    tx: &mpsc::Sender<T>,
    cancel: &CancellationToken,
) {
    while let Some(frame) = frames.pop_front() {
        tokio::select! {
            biased;
            _=cancel.cancelled()=>break,
            r=tx.send(frame)=>if r.is_err() {break},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, chunk: usize) -> f32 {
        let pcm: Vec<i16> = (0..24_000)
            .map(|i| (10_000.0 * (std::f32::consts::TAU * hz * i as f32 / 24_000.0).sin()) as i16)
            .collect();
        let mut down = Downsample::new();
        let mut out = Vec::new();
        for part in pcm.chunks(chunk) {
            out.extend(down.push(part.to_vec()));
        }
        out.extend(down.finish());
        let out: Vec<_> = out
            .into_iter()
            .map(|p| match p {
                Playback::Samples(frame) => frame,
                _ => unreachable!(),
            })
            .collect();
        // 1 s of speech, never truncated, and at most one padded frame more.
        assert!((50..=51).contains(&out.len()), "{}", out.len());
        let mid: Vec<f32> = out[5..45].iter().flatten().map(|&s| f32::from(s)).collect();
        (mid.iter().map(|s| s * s).sum::<f32>() / mid.len() as f32).sqrt() / 7071.0
    }

    #[test]
    fn downsampling_keeps_speech_and_removes_what_would_fold_back() {
        for hz in [200.0, 1000.0, 3000.0] {
            assert!((0.97..1.03).contains(&tone(hz, 1920)), "{hz}");
        }
        for hz in [4600.0, 6000.0, 9000.0] {
            assert!(tone(hz, 777) < 0.003, "{hz}: {}", tone(hz, 777));
        }
    }

    #[test]
    fn plain_speech_keeps_every_sample() {
        let pcm: Vec<i16> = (0..5000).collect();
        let mut plain = Plain::default();
        let mut out = Vec::new();
        for part in pcm.chunks(777) {
            out.extend(plain.push(part.to_vec()));
        }
        out.extend(plain.finish());
        assert!(out.iter().all(|f| f.len() == VOICE_FRAME));
        assert_eq!(out.concat()[..5000], pcm);
    }

    #[test]
    fn slower_computers_prepare_more_speech_first() {
        let text = "I don't have weather information for today.";
        assert_eq!(headroom(text, 0.8), 12);
        let slow = headroom(text, 1.2);
        // The shortfall of 3.2 s of speech made at 1.2 times its length.
        assert!((40..=80).contains(&slow), "{slow}");
        assert!(headroom(&"long ".repeat(200), 2.0) <= 162);
    }

    /// Plays three clauses in real time, as a group call does. With
    /// DCL_PHONE_TEST_OUTPUT, also writes what was heard for listening.
    #[tokio::test]
    #[ignore = "requires DCL_PHONE_TEST_VOICE containing verified phone setup assets"]
    async fn a_group_call_hears_an_answer_without_gaps() -> Result<()> {
        let dir = std::env::var_os("DCL_PHONE_TEST_VOICE").context("missing assets")?;
        let voice = Local::new(dir.into())
            .open("aiden", 1.1)
            .await
            .map_err(anyhow::Error::msg)?;
        for round in 0..3 {
            let (tx, mut rx) = mpsc::channel(500);
            let voice = voice.clone();
            let asked = Instant::now();
            tokio::spawn(async move {
                for clause in [
                    "You decided to meet on Tuesday.",
                    "The blue table costs forty dollars, and the shop closes at six in the evening.",
                    "Nobody has booked a room yet.",
                ] {
                    let cancel = CancellationToken::new();
                    voice.speak(clause, "en", &tx, &cancel).await.unwrap();
                }
            });
            let mut heard: Vec<i16> = rx.recv().await.context("no speech")?;
            let first = asked.elapsed();
            let (mut tick, mut gaps) = (tokio::time::interval(Duration::from_millis(20)), 0);
            tick.tick().await;
            loop {
                tick.tick().await;
                match rx.try_recv() {
                    Ok(frame) => heard.extend(frame),
                    Err(mpsc::error::TryRecvError::Empty) => {
                        gaps += 1;
                        heard.extend([0; VOICE_FRAME]);
                    }
                    Err(_) => break,
                }
            }
            let seconds = heard.len() as f32 / 24_000.0;
            println!("round {round}: first sound {first:?}, {seconds:.1} s, {gaps} gaps of 20 ms");
            assert!(seconds > 5.0);
            if let Some(path) = std::env::var_os("DCL_PHONE_TEST_OUTPUT") {
                let bytes: Vec<u8> = heard.iter().flat_map(|s| s.to_le_bytes()).collect();
                std::fs::write(path, bytes)?;
            }
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires DCL_PHONE_TEST_VOICE containing verified phone setup assets"]
    async fn worker_survives_barge_in_and_expires_only_while_idle() -> Result<()> {
        let local = Local::new(
            std::env::var_os("DCL_PHONE_TEST_VOICE")
                .context("missing assets")?
                .into(),
        );
        let voice = local.prepare().await?;
        let (tx, mut rx) = mpsc::channel(1);
        let cancel = CancellationToken::new();
        let task = tokio::spawn({
            let voice = voice.clone();
            let cancel = cancel.clone();
            async move {
                voice
                    .speak(
                        "Thank you for calling. We open every day at nine.",
                        "en",
                        &tx,
                        &cancel,
                    )
                    .await
            }
        });
        assert!(matches!(rx.recv().await, Some(Playback::Samples(_))));
        cancel.cancel();
        drop(rx);
        timeout(Duration::from_secs(5), task).await???;
        let next = local.prepare().await?;
        assert!(Arc::ptr_eq(&voice, &next));
        let (tx, mut rx) = mpsc::channel(512);
        next.speak("再见。", "zh", &tx, &CancellationToken::new())
            .await?;
        assert!(matches!(rx.try_recv(), Ok(Playback::Samples(_))));

        tokio::time::pause();
        let minute = Duration::from_secs(60);
        for _ in 0..4 {
            tokio::time::advance(minute).await;
            tokio::task::yield_now().await;
        }
        assert!(local.cache.lock().await.is_some());
        let weak = Arc::downgrade(&voice);
        drop(voice);
        drop(next);
        for _ in 0..4 {
            tokio::time::advance(minute).await;
            tokio::task::yield_now().await;
        }
        assert!(weak.upgrade().is_none());
        Ok(())
    }
}
