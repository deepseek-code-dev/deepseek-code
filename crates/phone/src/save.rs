//! One ordered writer per call. The playout task must never await disk or SQLite.
use crate::{Frame, SAMPLES};
use anyhow::{Context, Result};
use deepseek_code_im::{
    agent_port::{AgentPort, CallMessage, CallSession},
    calls::{Phase, Recording, Segment},
};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Arc, LazyLock},
};
use tokio::{runtime::Handle, sync::mpsc, task::JoinHandle};

enum Entry {
    Line(Value),
    Message(CallMessage, u64, u64),
    Audio(u64, Box<(Frame, Option<Frame>)>),
    End(&'static str, u64),
}

pub struct Writer {
    pub directory: PathBuf,
    tx: mpsc::Sender<Entry>,
    task: JoinHandle<Result<()>>,
}

const TAPS: usize = 16;

/// Band-limited value halfway between the two middle samples.
static HALF: LazyLock<[f32; TAPS]> = LazyLock::new(|| {
    use std::f32::consts::PI;
    let taps: [f32; TAPS] = std::array::from_fn(|i| {
        let x = i as f32 - (TAPS as f32 - 1.0) / 2.0;
        let window = (PI * x / TAPS as f32).cos();
        (PI * x).sin() / (PI * x) * window * window
    });
    let sum: f32 = taps.iter().sum();
    taps.map(|t| t / sum)
});

/// Telephone frames to 16 kHz, continuous across frames and 1 ms late.
/// Converting each frame on its own would click 50 times a second.
#[derive(Default)]
pub struct Upsample {
    past: [i16; TAPS - 1],
}
impl Upsample {
    pub fn push(&mut self, frame: &Frame) -> [i16; 2 * SAMPLES] {
        let mut pcm = [0; TAPS - 1 + SAMPLES];
        pcm[..TAPS - 1].copy_from_slice(&self.past);
        pcm[TAPS - 1..].copy_from_slice(frame);
        self.past.copy_from_slice(&pcm[SAMPLES..]);
        std::array::from_fn(|i| {
            let part = &pcm[i / 2..i / 2 + TAPS];
            if i % 2 == 0 {
                return part[TAPS / 2 - 1];
            }
            let sum: f32 = part
                .iter()
                .zip(HALF.iter())
                .map(|(&s, t)| f32::from(s) * t)
                .sum();
            sum.round() as i16
        })
    }
}

impl Writer {
    pub async fn open(
        dir: PathBuf,
        host: Arc<dyn AgentPort>,
        session: Arc<CallSession>,
    ) -> Result<Self> {
        let mut recording =
            tokio::task::spawn_blocking(move || Recording::open(&dir, 512 * 1024 * 1024)).await??;
        let directory = recording.dir().to_owned();
        // At most two seconds queued, in addition to the eight-second checkpoint.
        let (tx, mut rx) = mpsc::channel(100);
        let runtime = Handle::current();
        let task = tokio::task::spawn_blocking(move || {
            let mut serial = 0u64;
            let mut frames = 0;
            let (mut assistant, mut caller) = (Upsample::default(), Upsample::default());
            while let Some(entry) = rx.blocking_recv() {
                match entry {
                    Entry::Line(value) => recording.line(value)?,
                    Entry::Audio(at, audio) => {
                        recording.audio("assistant", at, &assistant.push(&audio.0))?;
                        if let Some(input) = &audio.1 {
                            recording.audio("caller", at, &caller.push(input))?;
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
        Ok(Self {
            directory,
            tx,
            task,
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsampling_is_continuous_across_frames() {
        for hz in [300.0, 1000.0, 3000.0] {
            let tone = |at: f32| 10_000.0 * (std::f32::consts::TAU * hz * at).sin();
            let mut up = Upsample::default();
            let mut out = Vec::new();
            for n in 0..10 {
                let frame = std::array::from_fn(|i| tone((n * SAMPLES + i) as f32 / 8000.0) as i16);
                out.extend(up.push(&frame));
            }
            // Delayed by the eight samples that the filter looks ahead.
            let worst = (2 * SAMPLES..out.len())
                .map(|i| (f32::from(out[i]) - tone((i as f32 / 2.0 - 8.0) / 8000.0)).abs())
                .fold(0.0, f32::max);
            assert!(worst < 300.0, "{hz} Hz: {worst}");
        }
    }
}
