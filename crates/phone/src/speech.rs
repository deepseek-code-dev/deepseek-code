use crate::{setup, Frame, SAMPLES};
use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use deepseek_code_asr::{PhoneAsr, PhoneEvent, PhoneSession};
use serde_json::{json, Value};
use std::{path::PathBuf, process::Stdio, sync::Arc};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout},
    sync::{mpsc, Mutex},
    time::{timeout, Duration, Instant},
};
use tokio_util::sync::CancellationToken;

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
    async fn recognize(&self, audio: Vec<f32>, lang: &str) -> Result<String>;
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
    async fn prepare(&self) -> Result<Arc<dyn Speech>>;
}

#[derive(Clone)]
pub struct Local {
    dir: PathBuf,
    cache: Arc<Mutex<Option<(Instant, Arc<Models>)>>>,
}
impl Local {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            cache: Arc::default(),
        }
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
        let (asr, worker) = tokio::join!(load, Worker::open(self.dir.clone()));
        let worker = worker.inspect_err(|_| eprintln!("[phone] speech worker unavailable; run dcl phone setup and check executable permissions"))?;
        let models = Arc::new(Models {
            asr: Arc::new(asr?.inspect_err(|_| {
                eprintln!("[phone] speech recognition unavailable; run dcl phone setup")
            })?),
            worker: Mutex::new(Some(worker)),
            dir: self.dir.clone(),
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

#[async_trait]
impl Factory for Local {
    async fn prepare(&self) -> Result<Arc<dyn Speech>> {
        // Cancelling the ringing call cannot cancel a blocking ASR load. Let
        // it finish under the cache lock instead of starting another copy.
        let local = self.clone();
        tokio::spawn(async move { local.load().await }).await?
    }
}

struct Models {
    asr: Arc<PhoneAsr>,
    worker: Mutex<Option<Worker>>,
    dir: PathBuf,
}

#[async_trait]
impl Speech for Models {
    fn listener(&self) -> Box<dyn Listener> {
        Box::new(self.asr.session())
    }
    async fn recognize(&self, audio: Vec<f32>, lang: &str) -> Result<String> {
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
        let mut slot =
            tokio::select! { _=cancel.cancelled()=>return Ok(()), s=self.worker.lock()=>s };
        // A timed-out or aborted synthesis must not leave chunks for the next call.
        let mut worker = match slot.take() {
            Some(w) => w,
            None => Worker::open(self.dir.clone()).await?,
        };
        timeout(
            Duration::from_secs(60),
            worker.synthesize(text, lang, output, cancel),
        )
        .await??;
        *slot = Some(worker);
        Ok(())
    }
}

struct Worker {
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
    async fn synthesize(
        &mut self,
        text: &str,
        lang: &str,
        tx: &mpsc::Sender<Playback>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let id = uuid::Uuid::new_v4().to_string();
        self.write(json!({"type":"synthesize","id":id,"text":text,"language":lang,"voice":"serena","seed":42})).await?;
        let mut cancelled = false;
        let mut pcm = Vec::new();
        let mut sent = false;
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
                    pcm.extend(
                        bytes
                            .chunks_exact(2)
                            .map(|b| i16::from_le_bytes([b[0], b[1]])),
                    );
                    while pcm.len() >= 3 * SAMPLES {
                        let frame = std::array::from_fn(|i| {
                            (pcm[i * 3..i * 3 + 3]
                                .iter()
                                .map(|&s| i32::from(s))
                                .sum::<i32>()
                                / 3) as i16
                        });
                        pcm.drain(..3 * SAMPLES);
                        tokio::select! {
                            biased;
                            _=cancel.cancelled()=>break,
                            r=tx.send(Playback::Samples(frame))=>if r.is_err() {break},
                        }
                        sent = true;
                    }
                }
                Some("cancelled" | "end") if cancelled => return Ok(()),
                Some("end") if sent && m["stop"] == "complete" => return Ok(()),
                _ => bail!("speech synthesis incomplete"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
