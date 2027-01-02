//! Spoken tempo: shorter silences and faster speech at the same pitch.
use deepseek_code_im::calls::VOICE_HZ;
use std::collections::VecDeque;

const MS: usize = VOICE_HZ as usize / 1000;
const BLOCK: usize = 10 * MS;
/// Louder than what the model puts between words, about -47 dBFS.
const QUIET: f32 = 150.0;
/// Kept before a word, so soft consonants survive.
const ONSET: usize = 40 * MS;

/// The model begins and ends every clause with up to a second of silence.
struct Trim {
    /// Silence kept after a word.
    pause: usize,
    input: Vec<i16>,
    held: VecDeque<i16>,
    started: bool,
    quiet: usize,
}

impl Trim {
    fn push(&mut self, pcm: &[i16]) -> Vec<i16> {
        self.input.extend_from_slice(pcm);
        let whole = self.input.len() / BLOCK * BLOCK;
        let rest = self.input.split_off(whole);
        let mut out = Vec::with_capacity(whole);
        for block in std::mem::replace(&mut self.input, rest).chunks(BLOCK) {
            let power = block.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>();
            if power > QUIET * QUIET * BLOCK as f32 {
                self.started = true;
                self.quiet = 0;
                out.extend(self.held.drain(..));
                out.extend_from_slice(block);
            } else if self.started && self.quiet < self.pause {
                self.quiet += BLOCK;
                out.extend_from_slice(block);
            } else {
                self.held.extend(block);
                let extra = self.held.len().saturating_sub(ONSET);
                self.held.drain(..extra);
            }
        }
        out
    }
}

const SEGMENT: usize = 30 * MS;
const OVERLAP: usize = 10 * MS;
/// Covers a whole period of the deepest voices.
const SEEK: usize = 8 * MS;

/// WSOLA: joins slices of the speech where their waves match best, so it gets
/// shorter without getting higher. Delays the sound by less than 50 ms.
struct Stretch {
    speed: f64,
    input: Vec<i16>,
    /// Where the next slice would start at exactly this speed.
    at: f64,
    /// What naturally follows the last slice.
    next: Option<usize>,
}

impl Stretch {
    fn push(&mut self, pcm: Vec<i16>) -> Vec<i16> {
        if self.speed == 1.0 {
            return pcm;
        }
        self.input.extend(pcm);
        let mut out = Vec::new();
        while self.input.len() >= self.at as usize + SEEK + SEGMENT + OVERLAP {
            let from = match self.next {
                None => {
                    out.extend_from_slice(&self.input[..SEGMENT]);
                    0
                }
                Some(next) => {
                    let tail = &self.input[next..next + OVERLAP];
                    let from = self.best(tail);
                    let slice = &self.input[from..from + SEGMENT];
                    out.extend(tail.iter().zip(slice).enumerate().map(|(i, (&a, &b))| {
                        let w = (i as f32 + 0.5) / OVERLAP as f32;
                        (f32::from(a) * (1.0 - w) + f32::from(b) * w).round() as i16
                    }));
                    out.extend_from_slice(&slice[OVERLAP..]);
                    from
                }
            };
            self.at += SEGMENT as f64 * self.speed;
            let next = from + SEGMENT;
            let used = next.min((self.at as usize).saturating_sub(SEEK));
            self.input.drain(..used);
            self.at -= used as f64;
            self.next = Some(next - used);
        }
        out
    }

    fn best(&self, tail: &[i16]) -> usize {
        let at = self.at as usize;
        let score = |from: usize| {
            let (mut same, mut power) = (0.0f32, 1.0f32);
            for (&a, &b) in tail.iter().zip(&self.input[from..]) {
                same += f32::from(a) * f32::from(b);
                power += f32::from(b) * f32::from(b);
            }
            same / power.sqrt()
        };
        (at.saturating_sub(SEEK)..=at + SEEK)
            .map(|from| (from, score(from)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map_or(at, |(from, _)| from)
    }

    fn finish(mut self) -> Vec<i16> {
        self.input.split_off(self.next.unwrap_or(0))
    }
}

pub(crate) struct Tempo {
    trim: Trim,
    stretch: Stretch,
}

impl Tempo {
    pub fn new(speed: f32, pause_ms: usize) -> Self {
        Self {
            trim: Trim {
                pause: pause_ms * MS,
                input: Vec::new(),
                held: VecDeque::new(),
                started: false,
                quiet: 0,
            },
            stretch: Stretch {
                speed: f64::from(speed),
                input: Vec::new(),
                at: 0.0,
                next: None,
            },
        }
    }
    pub fn speed(&self) -> f32 {
        self.stretch.speed as f32
    }
    pub fn push(&mut self, pcm: &[i16]) -> Vec<i16> {
        let pcm = self.trim.push(pcm);
        self.stretch.push(pcm)
    }
    pub fn finish(mut self) -> Vec<i16> {
        let rest = std::mem::take(&mut self.trim.input);
        let mut out = self.stretch.push(rest);
        out.extend(self.stretch.finish());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, ms: usize) -> Vec<i16> {
        (0..ms * MS)
            .map(|i| {
                let t = i as f32 / VOICE_HZ as f32;
                (8000.0 * (std::f32::consts::TAU * hz * t).sin()) as i16
            })
            .collect()
    }

    fn run(speed: f32, pcm: &[i16]) -> Vec<i16> {
        let mut tempo = Tempo::new(speed, 260);
        let mut out = Vec::new();
        for part in pcm.chunks(1777) {
            out.extend(tempo.push(part));
        }
        out.extend(tempo.finish());
        out
    }

    #[test]
    fn faster_speech_keeps_its_pitch_and_has_no_jumps() {
        for hz in [90.0, 130.0, 270.0] {
            let pcm = tone(hz, 3000);
            let out = run(1.2, &pcm);
            let ratio = pcm.len() as f32 / out.len() as f32;
            assert!((1.17..1.23).contains(&ratio), "{hz}: {ratio}");
            let ups = out.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count() as f32;
            let heard = ups / (out.len() as f32 / VOICE_HZ as f32);
            assert!((heard / hz - 1.0).abs() < 0.02, "{hz}: {heard}");
            let step = |x: &[i16]| x.windows(2).map(|w| (w[1] - w[0]).abs()).max().unwrap();
            assert!(step(&out) <= step(&pcm) * 3 / 2, "{hz}: {}", step(&out));
        }
    }

    #[test]
    fn long_silences_are_cut_and_speech_is_untouched() {
        let word = tone(200.0, 300);
        let mut pcm = vec![0; 500 * MS];
        pcm.extend(&word);
        pcm.extend(vec![0; 900 * MS]);
        pcm.extend(&word);
        pcm.extend(vec![0; 900 * MS]);
        let out = run(1.0, &pcm);
        assert_eq!(out.len(), 2 * (ONSET + word.len() + 260 * MS));
        assert_eq!(out[ONSET..ONSET + word.len()], word[..]);
        assert!(run(1.2, &[0; 4800]).is_empty());
        assert!(run(1.2, &word[..480]).len() == 480);
    }
}
