//! A second, minimal CDP connection to the same browser, for the frames that
//! run in their own process (cross-site iframes). chromiumoxide only sends
//! commands to page sessions, so commands for such a frame go over this
//! connection with the frame's own flat session id.
//!
//! Only methods chosen in this crate are sent; nothing here accepts a method
//! name from a script.

use anyhow::{anyhow, Context, Result};
use async_tungstenite::tungstenite::Message;
use futures::StreamExt;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

/// Command id → the session it was sent to and who waits for the reply.
type Waiters = Arc<Mutex<HashMap<u64, (Option<String>, oneshot::Sender<Result<Value, String>>)>>>;

pub(crate) struct Flat {
    out: mpsc::UnboundedSender<String>,
    waiters: Waiters,
    next: AtomicU64,
    /// Frame target id → session id on this connection.
    sessions: Arc<Mutex<HashMap<String, String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Flat {
    pub(crate) async fn connect(ws_url: &str) -> Result<Self> {
        let config = async_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(256 << 20))
            .max_frame_size(Some(256 << 20));
        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(10),
            async_tungstenite::tokio::connect_async_with_config(ws_url, Some(config)),
        )
        .await
        .context("timed out connecting to the browser for its frames")?
        .context("cannot open a frame connection to the browser")?;
        let (mut sink, mut stream) = ws.split();
        let (out, mut queue) = mpsc::unbounded_channel::<String>();
        let waiters: Waiters = Arc::default();
        let sessions: Arc<Mutex<HashMap<String, String>>> = Arc::default();
        let read_waiters = waiters.clone();
        let read_sessions = sessions.clone();
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    next = queue.recv() => match next {
                        Some(text) => {
                            if sink.send(Message::text(text)).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    },
                    incoming = stream.next() => match incoming {
                        Some(Ok(Message::Text(text))) => {
                            let Ok(message) = serde_json::from_str::<Value>(text.as_str()) else {
                                continue;
                            };
                            if let Some(id) = message["id"].as_u64() {
                                let waiter = read_waiters.lock().unwrap().remove(&id);
                                if let Some((_, waiter)) = waiter {
                                    let reply = match message.get("error") {
                                        Some(error) => Err(error["message"]
                                            .as_str()
                                            .unwrap_or("CDP error")
                                            .to_owned()),
                                        None => Ok(message["result"].clone()),
                                    };
                                    let _ = waiter.send(reply);
                                }
                            } else if message["method"] == "Target.detachedFromTarget" {
                                let gone = message["params"]["sessionId"].as_str().unwrap_or_default();
                                read_sessions.lock().unwrap().retain(|_, s| s != gone);
                                // No reply comes any more: end those waits now.
                                read_waiters.lock().unwrap().retain(|_, (session, _)| session.as_deref() != Some(gone));
                            }
                        }
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                }
            }
            // The connection ended: everyone waiting gets an error.
            read_waiters.lock().unwrap().clear();
            read_sessions.lock().unwrap().clear();
        });
        Ok(Self {
            out,
            waiters,
            next: AtomicU64::new(1),
            sessions,
            task,
        })
    }

    pub(crate) fn alive(&self) -> bool {
        !self.task.is_finished()
    }

    pub(crate) async fn call(
        &self,
        session: Option<&str>,
        method: &'static str,
        params: Value,
    ) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().unwrap().insert(id, (session.map(str::to_owned), tx));
        self.out
            .send(message.to_string())
            .map_err(|_| anyhow!("the frame connection is closed"))?;
        match tokio::time::timeout(Duration::from_secs(60), rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(error))) => {
                if error.contains("Session with given id not found") {
                    if let Some(session) = session {
                        self.sessions.lock().unwrap().retain(|_, s| s != session);
                    }
                    return Err(anyhow!("Frame was detached"));
                }
                Err(anyhow!(error))
            }
            Ok(Err(_)) if session.is_some() && self.alive() => Err(anyhow!("Frame was detached")),
            Ok(Err(_)) => Err(anyhow!("the frame connection is closed")),
            Err(_) => {
                self.waiters.lock().unwrap().remove(&id);
                Err(anyhow!("Timed out waiting for the frame"))
            }
        }
    }

    /// The flat session of the frame target `target_id`, attaching once.
    pub(crate) async fn session(&self, target_id: &str) -> Result<String> {
        if let Some(found) = self.sessions.lock().unwrap().get(target_id) {
            return Ok(found.clone());
        }
        let reply = self
            .call(
                None,
                "Target.attachToTarget",
                json!({"targetId": target_id, "flatten": true}),
            )
            .await?;
        let session = reply["sessionId"]
            .as_str()
            .ok_or_else(|| anyhow!("the frame gave no session"))?
            .to_owned();
        self.sessions
            .lock()
            .unwrap()
            .insert(target_id.to_owned(), session.clone());
        Ok(session)
    }
}

impl Drop for Flat {
    fn drop(&mut self) {
        self.task.abort();
    }
}
