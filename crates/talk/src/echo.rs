//! Takes dcl's own voice, and noise, out of what the microphone hears.
use anyhow::{anyhow, Result};
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use sonora::{
    config::{AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter, NoiseSuppression},
    AudioProcessing, StreamConfig,
};
use std::collections::VecDeque;

/// What recognizers take.
pub const HZ: usize = 16_000;
/// 10 ms.
pub const FRAME: usize = HZ / 100;

/// Converts a stream from one sample rate to another.
pub struct Rate {
    from: u32,
    to: u32,
    inner: Option<SincFixedIn<f32>>,
    input: Vec<f32>,
}

impl Rate {
    pub fn new(from: u32, to: u32) -> Result<Self> {
        let parameters = SincInterpolationParameters {
            sinc_len: 64,
            f_cutoff: 0.92,
            oversampling_factor: 128,
            interpolation: SincInterpolationType::Linear,
            window: WindowFunction::BlackmanHarris2,
        };
        let inner = (from != to)
            .then(|| {
                let ratio = f64::from(to) / f64::from(from);
                SincFixedIn::new(ratio, 1., parameters, from.div_ceil(100) as usize, 1)
            })
            .transpose()?;
        Ok(Self {
            from,
            to,
            inner,
            input: vec![],
        })
    }

    /// Starts again if the device changed its rate.
    pub fn follow(&mut self, from: u32, to: u32) -> Result<()> {
        if (self.from, self.to) != (from, to) {
            *self = Self::new(from, to)?;
        }
        Ok(())
    }

    pub fn push(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        let Some(inner) = &mut self.inner else {
            return Ok(samples.to_vec());
        };
        self.input.extend_from_slice(samples);
        let size = inner.input_frames_next();
        let mut output = vec![];
        let whole = self.input.len() / size * size;
        for part in self.input[..whole].chunks_exact(size) {
            output.append(&mut inner.process(&[part], None)?[0]);
        }
        self.input.drain(..whole);
        Ok(output)
    }
}

pub struct Canceller {
    processing: AudioProcessing,
    rates: [Rate; 2],
    waiting: [VecDeque<f32>; 2],
}

const PLAYED: usize = 0;
const CAPTURED: usize = 1;

impl Canceller {
    pub fn new() -> Result<Self> {
        let config = sonora::Config {
            high_pass_filter: Some(HighPassFilter::default()),
            echo_canceller: Some(EchoCanceller::default()),
            noise_suppression: Some(NoiseSuppression::default()),
            gain_controller2: Some(GainController2 {
                adaptive_digital: Some(AdaptiveDigital::default()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let stream = StreamConfig::new(HZ as u32, 1);
        let processing = AudioProcessing::builder()
            .config(config)
            .capture_config(stream)
            .render_config(stream)
            .build();
        Ok(Self {
            processing,
            rates: [Rate::new(48_000, HZ as u32)?, Rate::new(48_000, HZ as u32)?],
            waiting: Default::default(),
        })
    }

    fn frames(&mut self, side: usize, rate: u32, samples: &[f32]) -> Result<Vec<[f32; FRAME]>> {
        self.rates[side].follow(rate, HZ as u32)?;
        let waiting = &mut self.waiting[side];
        waiting.extend(self.rates[side].push(samples)?);
        let mut frames = vec![];
        while waiting.len() >= FRAME {
            let mut frame = [0.; FRAME];
            for (to, from) in frame.iter_mut().zip(waiting.drain(..FRAME)) {
                *to = from;
            }
            frames.push(frame);
        }
        Ok(frames)
    }

    /// What the speakers were given, silence too.
    pub fn played(&mut self, rate: u32, samples: &[f32]) -> Result<()> {
        for frame in self.frames(PLAYED, rate, samples)? {
            let mut out = [0.; FRAME];
            self.processing
                .process_render_f32(&[&frame], &mut [&mut out])
                .map_err(|e| anyhow!("echo reference: {e:?}"))?;
        }
        Ok(())
    }

    pub fn captured(&mut self, rate: u32, samples: &[f32]) -> Result<Vec<[f32; FRAME]>> {
        let mut clean = self.frames(CAPTURED, rate, samples)?;
        for frame in &mut clean {
            let mut out = [0.; FRAME];
            self.processing
                .process_capture_f32(&[&*frame], &mut [&mut out])
                .map_err(|e| anyhow!("echo cancellation: {e:?}"))?;
            *frame = out.map(|s| s.clamp(-1., 1.));
        }
        Ok(clean)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn energy(samples: &[f32]) -> f32 {
        samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32
    }

    #[test]
    fn a_tone_keeps_its_pitch_at_another_rate() {
        for (from, to) in [
            (44_100, 16_000),
            (48_000, 16_000),
            (24_000, 48_000),
            (16_000, 16_000),
        ] {
            let tone: Vec<f32> = (0..from)
                .map(|i| (i as f32 * 440. * std::f32::consts::TAU / from as f32).sin())
                .collect();
            let mut rate = Rate::new(from, to).unwrap();
            // Devices hand over blocks of any size.
            let out: Vec<f32> = tone
                .chunks(333)
                .flat_map(|c| rate.push(c).unwrap())
                .collect();
            assert!(
                out.len() as f32 > to as f32 * 0.97,
                "{from} {to}: {}",
                out.len()
            );
            let crossings = out.windows(2).filter(|w| w[0] < 0. && w[1] >= 0.).count();
            assert!((425..=441).contains(&crossings), "{from} {to}: {crossings}");
        }
    }

    #[test]
    fn its_own_voice_is_taken_out_of_the_microphone() {
        // Syllables of noise, which reach the microphone 60 ms later and quieter.
        let mut seed = 1u32;
        let played: Vec<f32> = (0..48_000 * 8)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let loud = if i / 9_600 % 3 == 2 { 0. } else { 0.25 };
                (seed >> 16) as f32 / 32768. * loud - loud
            })
            .collect();
        let delay = 48 * 60;
        let mut canceller = Canceller::new().unwrap();
        let (mut heard, mut raw) = (vec![], vec![]);
        for (n, block) in played.chunks(480).enumerate() {
            canceller.played(48_000, block).unwrap();
            let start = n * 480;
            let echo: Vec<f32> = (start..start + 480)
                .map(|i| i.checked_sub(delay).map_or(0., |i| played[i] * 0.3))
                .collect();
            let clean = canceller.captured(48_000, &echo).unwrap();
            if n >= 400 {
                raw.extend(echo);
                heard.extend(clean.into_iter().flatten());
            }
        }
        let (raw, heard) = (energy(&raw), energy(&heard));
        assert!(heard < raw / 1000., "{heard} of {raw}");
    }
}
