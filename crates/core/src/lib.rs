//! No I/O, executor, model protocol or built-in tools. The host owns the
//! transcript, approval policy and the implementation of one model step.
use std::future::Future;
use std::ops::ControlFlow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Round {
    pub index: usize,
    pub can_continue: bool,
}

/// A step either completes the turn or returns its state after applying tool
/// results or other feedback. On exhaustion the caller receives the last state
/// without making another request. A resumed provider keeps the same budget.
pub async fn drive<S, T, E, F: Future<Output = Result<ControlFlow<T, S>, E>>>(
    start: usize,
    limit: Option<usize>,
    mut state: S,
    mut step: impl FnMut(Round, S) -> F,
) -> Result<ControlFlow<T, S>, E> {
    let end = limit.unwrap_or(usize::MAX);
    for index in start..end {
        let round = Round {
            index,
            can_continue: index + 1 < end,
        };
        match step(round, state).await? {
            ControlFlow::Continue(next) => state = next,
            ControlFlow::Break(done) => return Ok(ControlFlow::Break(done)),
        }
    }
    Ok(ControlFlow::Continue(state))
}

/// A name on the wire can include the functions namespace exactly once.
pub fn unqualified_tool_name(name: &str) -> &str {
    name.strip_prefix("functions.").unwrap_or(name)
}

/// Keep call order. A mutating tool must run alone, even between read batches.
pub fn tool_batches<T>(calls: &[T], concurrent: impl Fn(&T) -> bool) -> impl Iterator<Item = &[T]> {
    calls.chunk_by(move |a, b| concurrent(a) && concurrent(b))
}

/// The handle may be an enum, a function, or a host-owned trait object. Only
/// registered handles are reachable; registering a duplicate never replaces it.
pub struct ToolRegistry<T> {
    entries: Vec<(String, T)>,
}

impl<T> Default for ToolRegistry<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<T> ToolRegistry<T> {
    pub fn register(&mut self, name: &str, tool: T) -> bool {
        if name.trim().is_empty() || unqualified_tool_name(name) != name || self.get(name).is_some()
        {
            return false;
        }
        self.entries.push((name.into(), tool));
        true
    }

    pub fn get(&self, name: &str) -> Option<&T> {
        let name = unqualified_tool_name(name);
        self.iter()
            .find_map(|(key, tool)| (key == name).then_some(tool))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &T)> {
        self.entries
            .iter()
            .map(|(name, tool)| (name.as_str(), tool))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Poll, Waker};

    #[test]
    fn resumed_loop_counts_requests_and_returns_unfinished_state() {
        let run = drive(2, Some(4), vec![], |round, mut history| async move {
            history.push((round.index, round.can_continue));
            Ok::<_, ()>(ControlFlow::<(), _>::Continue(history))
        });
        let result = std::pin::pin!(run).poll(&mut Context::from_waker(Waker::noop()));
        assert_eq!(
            result,
            Poll::Ready(Ok(ControlFlow::Continue(vec![(2, true), (3, false)])))
        );
    }

    #[test]
    fn registration_is_ordered_and_cannot_be_overwritten_or_double_qualified() {
        let mut tools = ToolRegistry::default();
        assert!(tools.register("B", 1));
        assert!(tools.register("A", 2));
        assert!(!tools.register("B", 3));
        assert!(!tools.register("functions.B", 4));
        assert_eq!(tools.get("functions.B"), Some(&1));
        assert_eq!(tools.get("functions.functions.B"), None);
        assert_eq!(tools.iter().map(|x| x.0).collect::<Vec<_>>(), ["B", "A"]);
        let calls = [true, true, false, false, true];
        assert_eq!(
            tool_batches(&calls, |v| *v)
                .map(<[_]>::len)
                .collect::<Vec<_>>(),
            [2, 1, 1, 1]
        );
    }
}
