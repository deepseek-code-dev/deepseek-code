//! Telephone endpoints need onset immediately (before the first draft), and
//! must keep advancing VAD while Qwen finishes the previous utterance.
use super::{Activity, CallLanguage, Finisher, Vad, FRAME, RATE, VAD};
use crate::{language, Engine};
use anyhow::{ensure, Context, Result};
use std::{
    path::Path,
    sync::{atomic::AtomicBool, Arc},
};

// Overlap the local decoder with the last 256 ms of a 416 ms pause. No
// speculative text goes to the caller, the session or a remote provider.
const DRAFT: usize = 5 * FRAME;
const PAUSE: usize = 13 * FRAME;
const PRE_ROLL: usize = 10 * FRAME;

pub struct PhoneAsr {
    vad: Vad,
    model: Finisher,
}

impl PhoneAsr {
    pub async fn install(dir: &Path) -> Result<()> {
        Engine::Qwen.install(dir).await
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
            voiced: 0,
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
    /// Eight voiced 32 ms frames. The pause before End is not speech.
    Sustained,
    Draft(Vec<f32>),
    Resumed,
    End(Vec<f32>),
}

pub struct PhoneSession {
    models: Arc<PhoneAsr>,
    activity: Activity,
    voiced: usize,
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
        let drafted = self.activity.quiet >= DRAFT;
        let end = self
            .activity
            .ended(&self.models.vad, &self.frame[..FRAME], PAUSE);
        self.audio.extend(self.frame.drain(..FRAME));
        // Never terminate mid-pause at the length cap: first invalidate a
        // stale draft on resumed speech, or let the normal endpoint fire.
        if end || (self.audio.len() >= 30 * RATE && !drafted) {
            self.activity.speaking = false;
            self.activity.quiet = 0;
            return Ok(Some(PhoneEvent::End(std::mem::take(&mut self.audio))));
        }
        if !self.activity.speaking {
            self.audio
                .drain(..self.audio.len().saturating_sub(PRE_ROLL));
        } else if !speaking {
            self.voiced = 1;
            return Ok(Some(PhoneEvent::Start));
        } else if self.activity.quiet == DRAFT {
            return Ok(Some(PhoneEvent::Draft(self.audio.clone())));
        } else if self.activity.quiet == 0 {
            self.voiced += 1;
            if self.voiced == 8 {
                return Ok(Some(PhoneEvent::Sustained));
            }
            if drafted {
                return Ok(Some(PhoneEvent::Resumed));
            }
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
