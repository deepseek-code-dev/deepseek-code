//! When the events of one response arrived. The merged response keeps what they
//! said, not their timing, which shows whether the provider streamed an answer
//! or sent it in one piece.
use serde_json::{json, Value};

/// A response that keeps switching event types cannot grow the metadata forever.
const MAX_RUNS: usize = 200;

struct Run {
    kind: String,
    count: usize,
    first: u64,
    last: u64,
}

#[derive(Default)]
pub(super) struct Timeline(Vec<Run>);

impl Timeline {
    /// Neighbouring events of one type share a row.
    pub(super) fn add(&mut self, kind: &str, at: u64) {
        let full = self.0.len() == MAX_RUNS;
        match self.0.last_mut() {
            Some(run) if run.kind == kind || full => {
                if run.kind != kind {
                    run.kind = "mixed".into();
                }
                run.count += 1;
                run.last = at;
            }
            _ => self.0.push(Run {
                kind: kind.to_owned(),
                count: 1,
                first: at,
                last: at,
            }),
        }
    }

    /// Milliseconds since the request was recorded, just before it was sent.
    pub(super) fn report(&self) -> Option<Value> {
        let (first, last) = (self.0.first()?, self.0.last()?);
        Some(json!({
            "first_event_ms": first.first,
            "last_event_ms": last.last,
            "events": self.0.iter().map(|run| json!({
                "type": run.kind, "count": run.count, "first_ms": run.first, "last_ms": run.last,
            })).collect::<Vec<_>>(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbouring_events_share_a_row_and_the_list_is_bounded() {
        let mut timeline = Timeline::default();
        assert!(timeline.report().is_none());
        for (kind, at) in [("created", 5), ("delta", 9), ("delta", 12), ("done", 13)] {
            timeline.add(kind, at);
        }
        let report = timeline.report().unwrap();
        assert_eq!(report["first_event_ms"], 5);
        assert_eq!(report["last_event_ms"], 13);
        assert_eq!(
            report["events"][1],
            json!({"type":"delta","count":2,"first_ms":9,"last_ms":12})
        );
        for at in 0..1000 {
            timeline.add(if at % 2 == 0 { "a" } else { "b" }, 20 + at);
        }
        let report = timeline.report().unwrap();
        let events = report["events"].as_array().unwrap();
        assert_eq!(events.len(), MAX_RUNS);
        assert_eq!(events.last().unwrap()["type"], "mixed");
        assert_eq!(report["last_event_ms"], 1019);
        assert_eq!(
            events
                .iter()
                .map(|e| e["count"].as_u64().unwrap())
                .sum::<u64>(),
            1004
        );
    }
}
