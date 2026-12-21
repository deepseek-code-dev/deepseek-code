//! A cross-provider transcript replay needs a real host decision. Tool permissions,
//! model messages, and previous confirmations must never authorize this transfer.
use anyhow::{ensure, Result};
use std::{cell::Cell, future::Future};
use tokio::sync::oneshot;

pub struct ReplayPrompt {
    pub description: String,
    pub answer: oneshot::Sender<bool>,
}

tokio::task_local! {
    static CONFIRM: (String, Cell<Option<oneshot::Sender<ReplayPrompt>>>);
}

/// Attach an interactive host to one operation. The answer cannot outlive the
/// operation, follow a spawned job, or be reused by a second request.
pub async fn with_confirmation<F: Future>(
    session: &str,
    sender: Option<oneshot::Sender<ReplayPrompt>>,
    operation: F,
) -> F::Output {
    CONFIRM
        .scope((session.to_owned(), Cell::new(sender)), operation)
        .await
}

/// `source` and `target` are provider/model labels, never URLs. `reason` is a
/// short local diagnostic, not the provider's error body.
pub(super) async fn approve_handoff_fallback(
    session: &str,
    source: &str,
    target: &str,
    estimated_tokens: u64,
    reason: &str,
) -> Result<()> {
    let description = format!(
        "Model handoff {source:?} → {target:?}: {reason}. Fallback would send the readable conversation history, including tool results (~{estimated_tokens} tokens), to {target:?} instead of only a summary."
    );
    let sender = CONFIRM
        .try_with(|(owner, sender)| {
            if owner == session {
                sender.take()
            } else {
                None
            }
        })
        .ok()
        .flatten();
    let Some(sender) = sender else {
        anyhow::bail!("{description} Cross-provider replay requires confirmation. Run /compact in an interactive dcl session to review, or switch back to the original provider. Original context preserved.");
    };
    let (answer, reply) = oneshot::channel();
    let approved = sender
        .send(ReplayPrompt {
            description,
            answer,
        })
        .is_ok()
        && matches!(reply.await, Ok(true));
    ensure!(
        approved,
        "Model handoff cancelled; cross-provider replay not approved. Original context preserved."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ask(session: &str) -> Result<()> {
        approve_handoff_fallback(
            session,
            "original/astra",
            "new/kimi",
            12345,
            "source unavailable",
        )
        .await
    }

    #[tokio::test]
    async fn approval_is_one_shot_and_scoped_to_the_session_and_task() {
        let err = ask("a").await.unwrap_err().to_string();
        for field in [
            "original/astra",
            "new/kimi",
            "source unavailable",
            "12345",
            "requires confirmation",
            "/compact",
        ] {
            assert!(err.contains(field), "{err}");
        }
        let (tx, rx) = oneshot::channel();
        let request = with_confirmation("a", Some(tx), async {
            assert!(ask("b").await.is_err());
            assert!(tokio::spawn(ask("a")).await.unwrap().is_err());
            ask("a").await.unwrap();
            assert!(ask("a").await.is_err());
        });
        tokio::join!(request, async {
            let prompt = rx.await.unwrap();
            assert!(prompt.description.contains("tool results"));
            prompt.answer.send(true).unwrap();
        });
        assert!(ask("a").await.is_err());
    }

    #[tokio::test]
    async fn denial_and_lost_hosts_never_grant_replay() {
        for answer in [Some(false), None] {
            let (tx, rx) = oneshot::channel();
            let request = with_confirmation("a", Some(tx), ask("a"));
            let (result, ()) = tokio::join!(request, async {
                let prompt = rx.await.unwrap();
                if let Some(value) = answer {
                    prompt.answer.send(value).unwrap();
                }
            });
            assert!(result.unwrap_err().to_string().contains("cancelled"));
        }
        let (tx, rx) = oneshot::channel();
        drop(rx);
        assert!(with_confirmation("a", Some(tx), ask("a")).await.is_err());
    }
}
