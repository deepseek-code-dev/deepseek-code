use super::{Segment, Speaker, Transcriber, Transcription};
use crate::{ImError, ImResult};
use std::f64::consts::PI;
use std::sync::LazyLock;

const RATE: u32 = 16_000;
const TAPS: usize = 81;

/// Streaming windowed-sinc low-pass, followed by rate conversion. Preserve
/// both filter history and the fractional sample clock across packet boundaries.
pub(super) struct Converter {
    rate: u32,
    taps: [f32; TAPS],
    history: [f32; TAPS],
    offset: usize,
    phase: u32,
    last: f32,
}

impl Converter {
    pub fn new(rate: u32) -> ImResult<Self> {
        if !(8000..=96000).contains(&rate) {
            return Err(ImError::Unsupported);
        }
        let cutoff = 0.43 * f64::from(RATE.min(rate)) / f64::from(rate);
        let mut taps = std::array::from_fn(|i| {
            let x = i as f64 - (TAPS / 2) as f64;
            let window = 0.5 - 0.5 * (2.0 * PI * i as f64 / (TAPS - 1) as f64).cos();
            let sinc = if x == 0.0 {
                2.0 * cutoff
            } else {
                (2.0 * PI * cutoff * x).sin() / (PI * x)
            };
            (sinc * window) as f32
        });
        let sum: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum);
        Ok(Self {
            rate,
            taps,
            history: [0.; TAPS],
            offset: 0,
            phase: 0,
            last: 0.,
        })
    }

    pub fn convert(&mut self, pcm: &[i16], channels: u16) -> ImResult<Vec<i16>> {
        let n = channels as usize;
        if !(1..=8).contains(&n)
            || pcm.is_empty()
            || pcm.len() % n != 0
            || pcm.len() / n > self.rate as usize
        {
            return Err(ImError::Unsupported);
        }
        let mut out = Vec::with_capacity(pcm.len() / n * RATE as usize / self.rate as usize + 1);
        for frame in pcm.chunks_exact(n) {
            let sample = frame.iter().map(|&s| s as i32).sum::<i32>() as f32 / n as f32;
            if self.rate == RATE {
                out.push(sample as i16);
                continue;
            }
            self.history[self.offset] = sample;
            self.offset = (self.offset + 1) % TAPS;
            self.phase += RATE;
            if self.phase < self.rate && self.rate % RATE == 0 {
                continue;
            }
            let (a, b) = self.history.split_at(self.offset);
            let filtered: f32 = b
                .iter()
                .chain(a)
                .zip(self.taps.iter())
                .map(|(x, h)| x * h)
                .sum();
            while self.phase >= self.rate {
                self.phase -= self.rate;
                out.push(
                    (filtered + (self.last - filtered) * self.phase as f32 / RATE as f32).round()
                        as i16,
                );
            }
            self.last = filtered;
        }
        Ok(out)
    }
}

pub(super) struct Track {
    converter: Converter,
    speaker: Speaker,
    stream: Option<Box<dyn Transcription>>,
    pub epoch: u64,
    /// First sample not yet covered by a final or an end-of-speech event.
    pub pending_ms: u64,
    pub end_ms: u64,
    silent_samples: usize,
    /// Since the microphone opened.
    unheard_samples: usize,
    sounded: bool,
}

impl Track {
    pub fn new(rate: u32) -> ImResult<Self> {
        Ok(Self {
            converter: Converter::new(rate)?,
            speaker: Speaker::default(),
            stream: None,
            epoch: 0,
            pending_ms: 0,
            end_ms: 0,
            silent_samples: 0,
            unheard_samples: 0,
            sounded: false,
        })
    }

    pub fn convert(&mut self, rate: u32, channels: u16, pcm: &[i16]) -> ImResult<Vec<i16>> {
        if self.converter.rate != rate {
            self.converter = Converter::new(rate)?;
        }
        self.converter.convert(pcm, channels)
    }

    pub fn push(
        &mut self,
        engine: &dyn Transcriber,
        at: u64,
        pcm: &[i16],
    ) -> ImResult<Vec<Segment>> {
        self.silent_samples = if pcm.iter().all(|s| s.unsigned_abs() < 32) {
            self.silent_samples + pcm.len()
        } else {
            0
        };
        self.unheard_samples += pcm.len();
        self.sounded |= self.silent_samples == 0;
        if self.stream.is_none() {
            if self.silent_samples > 0 {
                return Ok(vec![]);
            }
            self.epoch += 1;
            self.pending_ms = at;
            self.stream = Some(engine.open(&self.speaker)?);
        }
        self.stream.as_mut().unwrap().push(at, pcm)
    }

    /// The microphone closed again. Whether it was open for the length of a
    /// word and sent only silence, as noise suppression makes it do.
    pub fn closed(&mut self) -> bool {
        let samples = std::mem::take(&mut self.unheard_samples);
        !std::mem::take(&mut self.sounded) && samples >= 11_200
    }

    pub fn silent(&self) -> bool {
        self.silent_samples >= 12_800 && self.stream.is_some()
    }

    pub fn poll(&mut self) -> ImResult<Vec<Segment>> {
        self.stream
            .as_mut()
            .map_or_else(|| Ok(vec![]), |s| s.poll())
    }

    pub fn cancel_recognition(&mut self) {
        // The audio clock and low-pass filter belong to the WAV, not the ASR epoch.
        if let Some(mut stream) = self.stream.take() {
            stream.cancel();
        }
    }

    pub fn finish(&mut self) -> Option<Box<dyn Transcription>> {
        self.converter.history.fill(0.);
        self.converter.last = 0.;
        self.converter.phase = 0;
        self.silent_samples = 0;
        self.stream.take()
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        self.cancel_recognition();
    }
}

/// Long enough to keep the mirror of an "s" at 11 kHz out of the output: at
/// 13 kHz it would make speech sound raspy.
const HALF_TAPS: usize = 64;

/// Band-limited value halfway between the two middle samples.
static HALF: LazyLock<[f32; HALF_TAPS]> = LazyLock::new(|| {
    use std::f32::consts::PI;
    let taps: [f32; HALF_TAPS] = std::array::from_fn(|i| {
        let x = i as f32 - (HALF_TAPS as f32 - 1.0) / 2.0;
        let window = (PI * x / HALF_TAPS as f32).cos();
        (PI * x).sin() / (PI * x) * window * window
    });
    let sum: f32 = taps.iter().sum();
    taps.map(|t| t / sum)
});

/// Doubles the sample rate, continuous across frames and [`Doubler::LATE`]
/// samples late.
/// Converting each frame on its own would click 50 times a second.
pub struct Doubler {
    past: [i16; HALF_TAPS - 1],
}

impl Default for Doubler {
    fn default() -> Self {
        Self {
            past: [0; HALF_TAPS - 1],
        }
    }
}

impl Doubler {
    /// Samples the filter looks ahead. Push as many zeros to hear the end.
    pub const LATE: usize = HALF_TAPS / 2;

    pub fn push(&mut self, pcm: &[i16]) -> Vec<i16> {
        let mut all = self.past.to_vec();
        all.extend(pcm);
        self.past.copy_from_slice(&all[pcm.len()..]);
        all.windows(HALF_TAPS)
            .flat_map(|part| {
                let sum: f32 = part
                    .iter()
                    .zip(HALF.iter())
                    .map(|(&s, t)| f32::from(s) * t)
                    .sum();
                [part[HALF_TAPS / 2 - 1], sum.round() as i16]
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubling_is_continuous_across_frames() {
        for hz in [300.0, 1000.0, 3000.0] {
            let tone = |at: f32| 10_000.0 * (std::f32::consts::TAU * hz * at).sin();
            let mut up = Doubler::default();
            let input: Vec<i16> = (0..1600).map(|i| tone(i as f32 / 8000.0) as i16).collect();
            let out: Vec<i16> = input.chunks(137).flat_map(|p| up.push(p)).collect();
            assert_eq!(out.len(), 3200);
            let worst = (320..out.len())
                .map(|i| {
                    (f32::from(out[i]) - tone((i as f32 / 2.0 - Doubler::LATE as f32) / 8000.0))
                        .abs()
                })
                .fold(0.0, f32::max);
            assert!(worst < 300.0, "{hz} Hz: {worst}");
        }
    }
    #[test]
    fn doubling_adds_no_mirror_of_an_s() {
        // 11 kHz at 24 kHz is mirrored to 13 kHz at 48 kHz.
        let tone =
            |i: usize| (10_000.0 * (std::f32::consts::TAU * 11.0 / 24.0 * i as f32).sin()) as i16;
        let out = Doubler::default().push(&(0..4800).map(tone).collect::<Vec<_>>());
        let level = |hz: f32| {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, &s) in out[960..].iter().enumerate() {
                let (sin, cos) = (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin_cos();
                re += f32::from(s) * cos;
                im += f32::from(s) * sin;
            }
            re.hypot(im)
        };
        assert!(level(13_000.0) < level(11_000.0) / 100.0);
    }
    #[test]
    fn low_pass_rejects_aliases_and_keeps_packet_clock() {
        for (rate, f) in [(48000, 12000.), (48000, 1000.), (44100, 1000.)] {
            let input: Vec<i16> = (0..rate)
                .map(|i| (12000. * (i as f64 * 2. * PI * f / rate as f64).sin()) as i16)
                .collect();
            let mut c = Converter::new(rate).unwrap();
            let samples: Vec<i16> = input
                .chunks(137)
                .flat_map(|p| c.convert(p, 1).unwrap())
                .collect();
            assert_eq!(samples.len(), 16000);
            let peak = samples[100..]
                .iter()
                .map(|s| s.unsigned_abs())
                .max()
                .unwrap();
            if f > 8000. {
                assert!(peak < 100);
            } else {
                assert!(peak > 11000);
            }
        }
        assert!(Converter::new(48000).unwrap().convert(&[1], 2).is_err());
    }
}
