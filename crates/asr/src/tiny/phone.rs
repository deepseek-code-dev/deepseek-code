//! Telephone endpoints need onset immediately (before the first draft), and
//! must keep advancing VAD while Qwen finishes the previous utterance.
use super::{Activity, CallLanguage, Finisher, Vad, FRAME, PAUSE, PRE_ROLL, RATE, VAD};
use crate::{language, Engine};
use anyhow::{ensure, Context, Result};
use std::{
    path::Path,
    sync::{atomic::AtomicBool, Arc},
};

pub struct PhoneAsr {
    vad: Vad,
    model: Finisher,
}

impl PhoneAsr {
    pub async fn install(dir: &Path) -> Result<()> {
        Engine::Qwen.install(dir).await?;
        VAD.install(dir).await
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let data = VAD.load(dir, &AtomicBool::new(false))?;
        let vad = Vad::from_onnx(&data).map_err(anyhow::Error::msg)?;
        let model = Finisher::load(dir)?
            .filter(|m| m.qwen)
            .context("Qwen3-ASR is required")?;
        Ok(Self { vad, model })
    }

    pub fn session(self: &Arc<Self>) -> PhoneSession {
        PhoneSession {
            models: self.clone(),
            activity: Activity::default(),
            frame: Vec::with_capacity(FRAME),
            audio: Vec::new(),
        }
    }

    pub fn recognize(&self, audio: &[f32], lang: &str) -> Result<String> {
        self.model.text(
            audio,
            language(Some(lang))?,
            None,
            &mut CallLanguage::default(),
        )
    }
}

pub enum PhoneEvent {
    Start,
    End(Vec<f32>),
}

pub struct PhoneSession {
    models: Arc<PhoneAsr>,
    activity: Activity,
    frame: Vec<f32>,
    audio: Vec<f32>,
}

impl PhoneSession {
    /// A phone packet is shorter than one Silero frame.
    pub fn push(&mut self, pcm: &[i16]) -> Result<Option<PhoneEvent>> {
        ensure!(pcm.len() <= FRAME, "oversized phone packet");
        self.frame
            .extend(pcm.iter().map(|s| f32::from(*s) / 32768.));
        if self.frame.len() < FRAME {
            return Ok(None);
        }
        let speaking = self.activity.speaking;
        let end = self
            .activity
            .ended(&self.models.vad, &self.frame[..FRAME], PAUSE);
        self.audio.extend(self.frame.drain(..FRAME));
        if end || self.audio.len() >= 30 * RATE {
            self.activity.speaking = false;
            return Ok(Some(PhoneEvent::End(std::mem::take(&mut self.audio))));
        }
        if !self.activity.speaking {
            self.audio
                .drain(..self.audio.len().saturating_sub(PRE_ROLL));
        } else if !speaking {
            return Ok(Some(PhoneEvent::Start));
        }
        Ok(None)
    }

    pub fn finish(&mut self) -> Option<Vec<f32>> {
        if !self.activity.speaking {
            return None;
        }
        self.audio.append(&mut self.frame);
        self.activity.speaking = false;
        Some(std::mem::take(&mut self.audio))
    }
}
