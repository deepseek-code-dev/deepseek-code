//! One ordered writer per call. The playout task must never await disk or SQLite.
use crate::{Frame, SAMPLES};
use anyhow::{Context, Result};
use deepseek_code_im::{
    agent_port::{AgentPort, CallMessage, CallSession},
    calls::{Phase, Recording, Segment},
};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};
use tokio::{runtime::Handle, sync::mpsc, task::JoinHandle};

enum Entry {
    Line(Value),
    Message(CallMessage, u64, u64),
    Audio(u64, Box<(Frame, Option<Frame>)>),
    End(&'static str, u64),
}

pub struct Writer {
    tx: mpsc::Sender<Entry>,
    task: JoinHandle<Result<()>>,
}

pub fn upsample(frame: &Frame) -> [i16; 2 * SAMPLES] {
    std::array::from_fn(|i| {
        let s = frame[i / 2];
        if i % 2 == 0 || i / 2 + 1 == SAMPLES {
            s
        } else {
            ((i32::from(s) + i32::from(frame[i / 2 + 1])) / 2) as i16
        }
    })
}

impl Writer {
    pub async fn open(
        dir: PathBuf,
        host: Arc<dyn AgentPort>,
        session: Arc<CallSession>,
    ) -> Result<Self> {
        let mut recording =
            tokio::task::spawn_blocking(move || Recording::open(&dir, 512 * 1024 * 1024)).await??;
        // At most two seconds queued, in addition to the eight-second checkpoint.
        let (tx, mut rx) = mpsc::channel(100);
        let runtime = Handle::current();
        let task = tokio::task::spawn_blocking(move || {
            let mut serial = 0u64;
            let mut frames = 0;
            while let Some(entry) = rx.blocking_recv() {
                match entry {
                    Entry::Line(value) => recording.line(value)?,
                    Entry::Audio(at, audio) => {
                        recording.audio("assistant", at, &upsample(&audio.0))?;
                        if let Some(input) = &audio.1 {
                            recording.audio("caller", at, &upsample(input))?;
                        }
                        frames += 1;
                        if frames == 400 {
                            recording.checkpoint()?;
                            frames = 0;
                        }
                    }
                    Entry::Message(message, start, end) => {
                        let who = if message.assistant {
                            "assistant"
                        } else {
                            "caller"
                        };
                        serial += 1;
                        recording.segment(
                            who,
                            0,
                            who,
                            &Segment {
                                id: serial.to_string(),
                                start_ms: start,
                                end_ms: end,
                                phase: Phase::Final,
                                text: message.text.clone(),
                            },
                        )?;
                        runtime.block_on(host.append_call_message(&session, message))?;
                    }
                    Entry::End(reason, duration) => {
                        recording.line(json!({"duration_ms":duration}))?;
                        recording.checkpoint()?;
                        recording.close_audio()?;
                        recording.close(reason)?;
                        return Ok(());
                    }
                }
            }
            anyhow::bail!("call writer disconnected")
        });
        Ok(Self { tx, task })
    }

    fn push(&self, entry: Entry) -> Result<()> {
        self.tx
            .try_send(entry)
            .map_err(|_| anyhow::anyhow!("call writer stopped or overloaded"))
    }

    pub fn line(&self, value: Value) -> Result<()> {
        self.push(Entry::Line(value))
    }
    pub fn message(&self, message: CallMessage, start: u64, end: u64) -> Result<()> {
        self.push(Entry::Message(message, start, end))
    }
    pub fn audio(&self, at: u64, output: Frame, input: Option<Frame>) -> Result<()> {
        self.push(Entry::Audio(at, Box::new((output, input))))
    }
    pub fn stalled(&self) -> bool {
        self.tx.is_closed() || self.tx.capacity() == 0
    }

    pub async fn finish(self, reason: &'static str, duration: u64) -> Result<()> {
        let _ = self.tx.send(Entry::End(reason, duration)).await;
        self.task.await.context("join call writer")?
    }
}
