//! Updates that wait while a text selection keeps the screen still.
use super::Update;
use std::{
    collections::VecDeque,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};

/// How long a pressed mouse button may delay an update that cannot wait. The
/// release can get lost, for example when the terminal detaches.
const PRESSED: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct HeldUpdates {
    waiting: VecDeque<Update>,
    urgent_since: Option<Instant>,
}

impl HeldUpdates {
    /// Whether the selection has to give way: the session waits for this thread
    /// when the turn ends, and for an answer when it asks. Nobody may be there
    /// to remove the selection.
    pub(super) fn must_show(
        &mut self,
        updates: &Receiver<Update>,
        pressed: bool,
        now: Instant,
    ) -> bool {
        let urgent = loop {
            match updates.try_recv() {
                Ok(update) => {
                    let urgent = matches!(
                        update,
                        Update::Stop { .. }
                            | Update::Question(..)
                            | Update::Choice(..)
                            | Update::QuestionChoice(..)
                    );
                    self.waiting.push_back(update);
                    if urgent {
                        break true;
                    }
                }
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        if urgent {
            self.urgent_since.get_or_insert(now);
        }
        self.urgent_since
            .is_some_and(|since| !pressed || now.saturating_duration_since(since) >= PRESSED)
    }

    /// The next update in the order in which it was sent.
    pub(super) fn next(&mut self, updates: &Receiver<Update>) -> Result<Update, TryRecvError> {
        self.urgent_since = None;
        match self.waiting.pop_front() {
            Some(update) => Ok(update),
            None => updates.try_recv(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn stop() -> Update {
        Update::Stop {
            error: None,
            restart_continue: false,
        }
    }

    #[test]
    fn output_waits_for_the_selection_and_keeps_its_order() {
        let (send, receive) = channel();
        let mut held = HeldUpdates::default();
        send.send(Update::Text("one".into())).unwrap();
        assert!(!held.must_show(&receive, false, Instant::now()));
        send.send(Update::Text("two".into())).unwrap();
        for expected in ["one", "two"] {
            assert!(matches!(held.next(&receive), Ok(Update::Text(text)) if text == expected));
        }
        assert!(matches!(held.next(&receive), Err(TryRecvError::Empty)));
    }

    #[test]
    fn a_question_and_the_end_of_the_turn_do_not_wait() {
        let (send, receive) = channel();
        let mut held = HeldUpdates::default();
        send.send(Update::Text("last words".into())).unwrap();
        send.send(stop()).unwrap();
        assert!(held.must_show(&receive, false, Instant::now()));
        assert!(matches!(held.next(&receive), Ok(Update::Text(_))));
        assert!(matches!(held.next(&receive), Ok(Update::Stop { .. })));

        let (reply, _answer) = tokio::sync::oneshot::channel();
        send.send(Update::Question("Continue?".into(), reply))
            .unwrap();
        assert!(held.must_show(&receive, false, Instant::now()));
    }

    #[test]
    fn a_pressed_button_delays_the_end_only_briefly() {
        let (send, receive) = channel();
        let mut held = HeldUpdates::default();
        let start = Instant::now();
        send.send(stop()).unwrap();
        assert!(!held.must_show(&receive, true, start));
        assert!(held.must_show(&receive, false, start));
        assert!(held.must_show(&receive, true, start + PRESSED));
    }
}
