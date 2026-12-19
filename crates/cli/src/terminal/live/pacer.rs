//! Spreads streamed text over the time until the next delivery is expected, so
//! a reply grows steadily instead of jumping by whatever one network read held.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const SHORTEST: Duration = Duration::from_millis(16);
/// Nothing waits longer than this, so the screen never falls behind the model.
const LONGEST: Duration = Duration::from_millis(250);

pub(super) enum Piece {
    Text(String),
    Thinking(String, Option<super::super::tool_view::Role>),
}
impl Piece {
    fn text(&mut self) -> &mut String {
        match self {
            Piece::Text(text) | Piece::Thinking(text, _) => text,
        }
    }
}

pub(super) struct Pacer {
    queue: VecDeque<Piece>,
    characters: usize,
    gap: Duration,
    arrived: Option<Instant>,
    due: Instant,
    shown: Instant,
}
impl Default for Pacer {
    fn default() -> Self {
        let now = Instant::now();
        Self { queue: VecDeque::new(), characters: 0, gap: Duration::from_millis(60), arrived: None, due: now, shown: now }
    }
}
impl Pacer {
    pub(super) fn push(&mut self, mut piece: Piece, now: Instant) {
        let count = piece.text().chars().count();
        if count == 0 {
            return;
        }
        if self.queue.is_empty() {
            self.shown = now;
        }
        match self.arrived.map(|at| now.saturating_duration_since(at)) {
            // Parts of one delivery.
            Some(gap) if gap < Duration::from_millis(4) => {}
            // A pause says nothing about the pace of the stream.
            Some(gap) if gap > LONGEST * 2 => {}
            Some(gap) => self.gap = ((self.gap * 2 + gap) / 3).clamp(SHORTEST, LONGEST),
            None => {}
        }
        self.arrived = Some(now);
        self.due = now + self.gap;
        self.characters += count;
        self.queue.push_back(piece);
    }

    /// What to add to the screen in this frame.
    pub(super) fn take(&mut self, now: Instant) -> Vec<Piece> {
        if self.queue.is_empty() {
            return Vec::new();
        }
        let left = self.due.saturating_duration_since(now);
        let passed = now.saturating_duration_since(self.shown);
        self.shown = now;
        if left.is_zero() {
            return self.take_all();
        }
        let share = passed.as_secs_f64() / (passed + left).as_secs_f64();
        let mut count = (self.characters as f64 * share).ceil() as usize;
        let mut pieces = Vec::new();
        while count > 0 {
            let Some(mut piece) = self.queue.pop_front() else { break };
            let text = piece.text();
            let Some((at, _)) = text.char_indices().nth(count) else {
                let length = text.chars().count();
                count -= length;
                self.characters -= length;
                pieces.push(piece);
                continue;
            };
            let rest = text.split_off(at);
            self.characters -= count;
            self.queue.push_front(match &piece {
                Piece::Text(_) => Piece::Text(rest),
                Piece::Thinking(_, role) => Piece::Thinking(rest, *role),
            });
            pieces.push(piece);
            break;
        }
        pieces
    }

    pub(super) fn take_all(&mut self) -> Vec<Piece> {
        self.characters = 0;
        self.queue.drain(..).collect()
    }

    /// How long the input reader may block before the next frame.
    pub(super) fn wait(&self, now: Instant) -> Duration {
        let streaming = self.arrived.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(1));
        if streaming { Duration::from_millis(12) } else { Duration::from_millis(25) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(pieces: Vec<Piece>) -> String {
        pieces.into_iter().map(|mut piece| std::mem::take(piece.text())).collect()
    }

    #[test]
    fn a_burst_is_spread_over_frames_without_losing_text() {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        let mut sent = String::new();
        let mut seen = String::new();
        let mut largest = 0;
        for frame in 0..400u64 {
            let now = start + Duration::from_millis(frame * 16);
            if frame % 10 == 0 && frame < 300 {
                let text = format!("界面第{frame}块 some words in one read; ").repeat(2);
                sent.push_str(&text);
                pacer.push(Piece::Text(text), now);
            }
            let part = shown(pacer.take(now));
            if frame > 60 {
                largest = largest.max(part.chars().count());
            }
            seen.push_str(&part);
        }
        assert_eq!(seen, sent);
        assert!(largest <= 16, "one frame showed {largest} of about 68 characters");
    }

    #[test]
    fn text_is_never_held_longer_than_the_limit() {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        for delivery in 0..10u32 {
            pacer.push(Piece::Text("x".repeat(50_000)), start + Duration::from_millis(400) * delivery);
        }
        let last = start + Duration::from_millis(3600);
        assert_eq!(pacer.take(last + LONGEST).iter_mut().map(|p| p.text().len()).sum::<usize>(), 500_000);
        assert!(pacer.take_all().is_empty());
    }

    #[test]
    fn reasoning_and_answer_keep_their_order_and_kind() {
        let now = Instant::now();
        let mut pacer = Pacer::default();
        pacer.push(Piece::Thinking("why".into(), None), now);
        pacer.push(Piece::Text("answer".into()), now);
        let mut kinds = String::new();
        for step in 1..20 {
            for mut piece in pacer.take(now + Duration::from_millis(step * 5)) {
                let mark = if matches!(piece, Piece::Text(_)) { "T" } else { "R" };
                kinds.push_str(&mark.repeat(piece.text().len()));
            }
        }
        assert_eq!(kinds, "RRRTTTTTT");
    }
}
