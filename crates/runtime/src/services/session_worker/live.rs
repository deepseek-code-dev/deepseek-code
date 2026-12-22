//! Pushes a turn's events to the terminals that watch it.
//!
//! The event log stays the only record. A pushed event carries its place in
//! that log, so a terminal that missed one reads the gap from the file.

use super::*;
use std::sync::Arc;
use tokio::io::AsyncReadExt as _;
use tokio::sync::{broadcast, mpsc};

/// One event of the log, and where it starts and ends there.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pushed {
    turn: String,
    pub start: u64,
    pub next: u64,
    pub event: serde_json::Value,
}

static EVENTS: std::sync::LazyLock<broadcast::Sender<Arc<Pushed>>> =
    std::sync::LazyLock::new(|| broadcast::channel(1024).0);

/// Called after the event is in the log, with the log's length.
pub(super) fn publish(log: &Path, next: u64, bytes: usize, event: &serde_json::Value) {
    if EVENTS.receiver_count() == 0 {
        return;
    }
    let Some(turn) = log.parent().and_then(Path::file_name) else {
        return;
    };
    let _ = EVENTS.send(Arc::new(Pushed {
        turn: turn.to_string_lossy().into_owned(),
        start: next.saturating_sub(bytes as u64),
        next,
        event: event.clone(),
    }));
}

/// The worker's side: sends the turn's events until the terminal leaves.
pub async fn serve(mut stream: LocalStream, turn: String) {
    let mut events = EVENTS.subscribe();
    if write_reply(&mut stream, &Reply::ok(None)).await.is_err() {
        return;
    }
    let (mut reader, mut writer) = tokio::io::split(stream);
    let send = async {
        loop {
            let pushed = match events.recv().await {
                Ok(pushed) => pushed,
                // The terminal notices the gap and reads it from the log.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            };
            if pushed.turn != turn {
                continue;
            }
            let Ok(mut bytes) = serde_json::to_vec(&*pushed) else {
                continue;
            };
            bytes.push(b'\n');
            if writer.write_all(&bytes).await.is_err() || writer.flush().await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = send => {}
        // The terminal sends nothing more; this returns when it disconnects.
        _ = reader.read_u8() => {}
    }
}

/// The terminal's side: a channel that closes when the worker stops pushing.
/// `None` when the turn does not run in a session worker.
pub async fn follow(root: &Path, session: &str, turn: &str) -> Option<mpsc::Receiver<Pushed>> {
    let worker = current(root, session).ok()??;
    let request = Request::Follow { id: turn.into() };
    let stream = tokio::time::timeout(Duration::from_millis(300), async {
        let stream = send_request(&worker.endpoint, &request).await?;
        let (stream, reply) = read_reply(stream).await?;
        reply.checked()?;
        anyhow::Ok(stream)
    })
    .await
    .ok()?
    .ok()?;
    let (sender, receiver) = mpsc::channel(1024);
    tokio::spawn(async move {
        let mut lines = BufReader::new(stream).split(b'\n');
        loop {
            let line = tokio::select! {
                line = lines.next_segment() => line,
                () = sender.closed() => return,
            };
            let Ok(Some(line)) = line else { return };
            let Ok(pushed) = serde_json::from_slice(&line) else {
                return;
            };
            if sender.send(pushed).await.is_err() {
                return;
            }
        }
    });
    Some(receiver)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_the_watched_turn_is_pushed_with_its_place_in_the_log() {
        let root = tempfile::tempdir().unwrap();
        let log = |turn: &str| {
            let dir = root.path().join(turn);
            fs::create_dir_all(&dir).unwrap();
            dir.join("output.jsonl")
        };
        let (client, server) = tokio::io::duplex(64 * 1024);
        let served = tokio::spawn(serve(Box::new(server), "mine".into()));
        let mut lines = BufReader::new(client).lines();
        assert!(lines.next_line().await.unwrap().unwrap().contains("\"ok\":true"));
        let event = |text: &str| serde_json::json!({"type": "text", "delta": text});
        publish(&log("other"), 10, 10, &event("no"));
        publish(&log("mine"), 30, 12, &event("yes"));
        let line = lines.next_line().await.unwrap().unwrap();
        let pushed: Pushed = serde_json::from_str(&line).unwrap();
        assert_eq!((pushed.start, pushed.next), (18, 30));
        assert_eq!(pushed.event, event("yes"));
        drop(lines);
        tokio::time::timeout(Duration::from_secs(5), served).await.unwrap().unwrap();
    }
}
