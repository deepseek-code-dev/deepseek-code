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
const INTERRUPT: usize = 8 * FRAME;

// A 240 ms sound can intersect nine 32 ms frames, and Silero can stay
// positive into silence. Count only audible parts of positive frames.
#[derive(Default)]
pub(super) struct Interruption {
    voiced: usize,
    quiet: usize,
}

impl Interruption {
    pub(super) fn push(&mut self, frame: &[f32], speech: bool) -> bool {
        if self.voiced >= INTERRUPT {
            return false;
        }
        for part in frame.chunks_exact(FRAME / 4) {
            // 8 ms at -54 dBFS (64 RMS in i16), after packet echo suppression.
            if speech
                && part.iter().map(|s| s * s).sum::<f32>() >= part.len() as f32 / 512_f32.powi(2)
            {
                self.quiet = 0;
                self.voiced += part.len();
                if self.voiced >= INTERRUPT {
                    return true;
                }
            } else {
                self.quiet += part.len();
                if self.quiet >= 3 * FRAME {
                    self.voiced = 0;
                }
            }
        }
        false
    }
}

fn detector(data: &[u8]) -> Result<Arc<Vad>> {
    let vad = Vad::from_onnx(data).map_err(anyhow::Error::msg)?;
    Ok(Arc::new(vad))
}

pub struct PhoneAsr {
    vad: Arc<Vad>,
    model: Finisher,
}

impl PhoneAsr {
    pub async fn install(dir: &Path) -> Result<()> {
        Engine::Qwen.install(dir).await
    }

    pub fn load(dir: &Path) -> Result<Self> {
        let vad = detector(&VAD.load(dir, &AtomicBool::new(false))?)?;
        let model = Finisher::load(dir, crate::gguf::QUICK)?
            .filter(|m| m.qwen)
            .context("Qwen3-ASR is required")?;
        Ok(Self { vad, model })
    }

    pub fn session(self: &Arc<Self>) -> PhoneSession {
        PhoneSession::new(self.vad.clone(), PAUSE)
    }

    pub fn recognize(&self, audio: &[f32], lang: &str) -> Result<String> {
        self.model.text(
            audio,
            language(Some(lang))?,
            None,
            &std::sync::Mutex::new(CallLanguage::default()),
            "",
        )
    }
}

pub enum PhoneEvent {
    Start,
    /// 256 ms of audible speech. The pause before End is not speech.
    Sustained,
    Draft(Vec<f32>),
    Resumed,
    End(Vec<f32>),
}

pub struct PhoneSession {
    vad: Arc<Vad>,
    pause: usize,
    activity: Activity,
    interruption: Interruption,
    frame: Vec<f32>,
    audio: Vec<f32>,
}

impl PhoneSession {
    fn new(vad: Arc<Vad>, pause: usize) -> Self {
        Self {
            vad,
            pause,
            activity: Activity::default(),
            interruption: Interruption::default(),
            frame: Vec::with_capacity(FRAME),
            audio: Vec::new(),
        }
    }

    /// Finds the turns only, for speech that is recognized elsewhere.
    /// `pause_ms` of silence end a turn.
    pub fn turns(pause_ms: usize) -> Result<Self> {
        let vad = detector(&crate::weights::Asset::detector()?)?;
        Ok(Self::new(vad, pause_ms * RATE / 1000))
    }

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
            .ended(&self.vad, &self.frame[..FRAME], self.pause);
        if !speaking {
            self.interruption = Interruption::default();
        }
        let sustained = self.activity.speaking
            && self
                .interruption
                .push(&self.frame[..FRAME], self.activity.quiet == 0);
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
            return Ok(Some(PhoneEvent::Start));
        } else if self.activity.quiet == DRAFT {
            return Ok(Some(PhoneEvent::Draft(self.audio.clone())));
        } else if sustained {
            return Ok(Some(PhoneEvent::Sustained));
        } else if self.activity.quiet == 0 && drafted {
            return Ok(Some(PhoneEvent::Resumed));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ack_does_not_round_up_to_a_phone_interruption() {
        for offset in 0..8 {
            let mut gate = Interruption::default();
            let mut input = [0.; 12 * FRAME];
            let start = offset * RATE / 250;
            input[start..start + 240 * RATE / 1000].fill(0.1);
            // Even if VAD labels every frame as speech, don't count padding.
            assert!(!input.chunks_exact(FRAME).any(|f| gate.push(f, true)));
        }
    }

    #[test]
    fn separate_blips_do_not_accumulate_and_long_speech_fires_once() {
        let mut gate = Interruption::default();
        let voice = [0.1; FRAME];
        for _ in 0..5 {
            assert!(!gate.push(&voice, true));
        }
        for _ in 0..3 {
            assert!(!gate.push(&voice, false));
        }
        for n in 1..=16 {
            assert_eq!(gate.push(&voice, true), n == 8);
        }
    }
}
