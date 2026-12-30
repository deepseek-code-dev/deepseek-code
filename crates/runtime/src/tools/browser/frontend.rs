//! After the two foreground acknowledgements, the same private stream carries
//! approved Browser calls back to the terminal. Neither endpoint is published.
//! The terminal binds the root and session, and never lends its Vault scope.
use super::{
    failure, native, BrowserError, BrowserFailure, BrowserTarget, OriginCheck, OriginFailure,
};
use crate::{
    services::session_worker::LocalStream,
    tools::login_links::{LoginLinks, OPEN},
};
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Never sent over the worker stream. No page creation, script, or history.
pub async fn enter_otp(
    root: &Path,
    session: &str,
    prompt: impl FnOnce(&str, &str) -> Option<deepseek_code_vault::Zeroizing<String>>,
) -> Result<bool> {
    let controller = browser_use_rs::session::current(&native::paths(root, session))
        .context("No local Browser session. Complete verification in the browser.")?;
    let _running = controller.begin().context("Browser is busy.")?;
    let slot = controller.slot.lock().await;
    let page = slot.as_ref().context("No page is open.")?;
    page.enter_otp(prompt).await.map_err(anyhow::Error::msg)
}

#[derive(Serialize, Deserialize)]
enum Request {
    Run(Value),
    Check(BrowserTarget, bool),
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Done(Result<Value, BrowserError>),
    Checked(OriginCheck),
    Redeem,
}

// A session worker admits one turn at a time. Its tool tasks can be spawned
// on different threads, so a tokio task-local cannot carry this capability.
pub(super) struct Client {
    root: PathBuf,
    session: String,
    stream: tokio::sync::Mutex<Option<LocalStream>>,
}

static CLIENT: Mutex<Option<Arc<Client>>> = Mutex::new(None);

pub fn route(stream: LocalStream, root: &Path, session: &str) -> impl Drop {
    struct Turn;
    impl Drop for Turn {
        fn drop(&mut self) {
            CLIENT.lock().unwrap().take();
        }
    }
    *CLIENT.lock().unwrap() = Some(Arc::new(Client {
        root: root.to_owned(),
        session: session.to_owned(),
        stream: tokio::sync::Mutex::new(Some(stream)),
    }));
    Turn
}

pub(super) fn client(root: &Path, session: &str) -> Option<Arc<Client>> {
    CLIENT
        .lock()
        .unwrap()
        .as_ref()
        .filter(|c| c.root == root && c.session == session)
        .cloned()
}

const MAX_FRAME: usize = 32 * 1024 * 1024;

async fn send(stream: &mut LocalStream, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX_FRAME, "Browser frame too large");
    stream.write_u32(bytes.len() as u32).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    Ok(())
}

async fn receive<T: DeserializeOwned>(stream: &mut LocalStream) -> Result<T> {
    let len = stream.read_u32().await? as usize;
    ensure!(len <= MAX_FRAME, "Browser frame too large");
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

impl Client {
    async fn exchange(&self, request: Request, links: Option<&LoginLinks>) -> Result<Reply> {
        let mut slot = self.stream.try_lock().map_err(|_| native::busy())?;
        // Cancellation or a partial frame must close the stream. Never retry
        // here, or fall through to opening a second page in this process.
        let mut stream = slot
            .take()
            .context("Browser frontend disconnected; no script sent")?;
        let exchange = async {
            send(&mut stream, &request).await?;
            let mut reply = receive(&mut stream).await?;
            if let Reply::Redeem = reply {
                let Request::Run(input) = &request else {
                    anyhow::bail!("Unexpected ticket request")
                };
                ensure!(input["code"] == OPEN, "Unexpected ticket request");
                let args = &input["args"];
                let url = links
                    .context("Missing ticket")?
                    .take(
                        args["origin"].as_str().unwrap_or_default(),
                        args["ref"].as_str().unwrap_or_default(),
                    )
                    .map_err(|e| e.to_string());
                send(&mut stream, &url).await?;
                reply = receive(&mut stream).await?;
            }
            Ok::<Reply, anyhow::Error>(reply)
        };
        let reply = tokio::time::timeout(Duration::from_secs(960), exchange).await;
        match reply {
            Ok(Ok(reply)) => {
                *slot = Some(stream);
                Ok(reply)
            }
            _ => Err(failure(
                Some(BrowserFailure::OutcomeUnknown),
                "Browser frontend reply lost; do not replay",
            )),
        }
    }

    pub(super) async fn run(&self, input: &Value, links: Option<&LoginLinks>) -> Result<Value> {
        match self.exchange(Request::Run(input.clone()), links).await? {
            Reply::Done(result) => Ok(result?),
            _ => Err(failure(
                Some(BrowserFailure::OutcomeUnknown),
                "Invalid Browser reply; do not replay",
            )),
        }
    }

    pub(super) async fn check(&self, target: &BrowserTarget, explicit: bool) -> OriginCheck {
        match self
            .exchange(Request::Check(target.clone(), explicit), None)
            .await
        {
            Ok(Reply::Checked(check)) => check,
            _ => OriginCheck::Failed(OriginFailure::Unavailable),
        }
    }
}

pub(super) enum Tickets<'a> {
    Local(&'a LoginLinks),
    Worker(&'a mut LocalStream),
}

impl Tickets<'_> {
    /// Only after the controller checked the actual page origin. A worker can
    /// redeem only the ticket of the exact approved call, not a peer-supplied ID.
    pub(super) async fn take(self, origin: &str, reference: &str) -> Result<String> {
        match self {
            Self::Local(links) => links.take(origin, reference),
            Self::Worker(stream) => {
                send(stream, &Reply::Redeem).await?;
                receive::<Result<String, String>>(stream)
                    .await?
                    .map_err(anyhow::Error::msg)
            }
        }
    }
}

pub async fn serve(mut stream: LocalStream, root: PathBuf, session: String) {
    while let Ok(request) = receive(&mut stream).await {
        let reply = match request {
            Request::Run(input) => {
                let run = async {
                    native::selected()?;
                    if input["code"] == OPEN {
                        return native::execute_here(
                            &root,
                            &session,
                            &input,
                            false,
                            Some(Tickets::Worker(&mut stream)),
                        )
                        .await;
                    }
                    ensure!(
                        !super::needs_this_computer(&input),
                        "No Vault access through worker IPC"
                    );
                    tokio::select! {
                        biased;
                        _ = stream.read_u8() => anyhow::bail!("Browser request cancelled"),
                        result = native::execute_here(&root, &session, &input, false, None) => result,
                    }
                };
                let result = crate::tools::vault::scope(None, run).await;
                Reply::Done(result.map_err(|error| {
                    error
                        .downcast::<BrowserError>()
                        .unwrap_or_else(|e| BrowserError {
                            kind: None,
                            message: e.to_string(),
                            target: None,
                        })
                }))
            }
            Request::Check(target, explicit) => {
                Reply::Checked(native::check_origin(&root, &session, &target, explicit).await)
            }
        };
        if send(&mut stream, &reply).await.is_err() {
            break;
        }
    }
}

/// Only a local page (or a call using it) prevents idle worker expiry.
pub fn active(root: &Path, session: &str) -> bool {
    native::active(root, session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::browser::{classify_failure, CheckOrigin};
    use serde_json::json;

    #[tokio::test]
    async fn foreground_browser_stays_in_terminal_across_turns_and_rejects_worker_vault(
    ) -> Result<()> {
        let worker = tempfile::tempdir()?;
        let terminal = tempfile::tempdir()?;
        let root = worker.path();
        let session = "foreground";
        let script = json!({"code":"return 'ready'", "ensure_page":false});
        for _ in 0..2 {
            let (a, b) = tokio::io::duplex(4096);
            let server = tokio::spawn(serve(Box::new(a), terminal.path().into(), session.into()));
            let turn = route(Box::new(b), root, session);
            assert!(client(root, "other").is_none());
            assert!(client(terminal.path(), session).is_none());
            let save = json!({"code":"browserUse.saveToVault()", "args":{}});
            let err = native::execute(root, session, &save, false, None)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("authorized local foreground"));
            assert!(native::execute(root, session, &script, true, None)
                .await
                .is_err());
            assert_eq!(
                native::execute(root, session, &script, false, None).await?,
                "ready"
            );
            assert!(!native::binding_hint(root, session).contains("task_id="));
            let id = browser_use_rs::session::task_id(session);
            assert!(
                native::binding_hint(terminal.path(), session).contains(&format!("task_id={id}"))
            );
            let target = BrowserTarget {
                base: "native".into(),
                session: session.into(),
                id,
            };
            assert_eq!(
                native::Native
                    .check_origin(root, session, &target, false)
                    .await,
                OriginCheck::Closed
            );
            drop(turn);
            server.await?;
            assert!(client(root, session).is_none());
        }
        assert_eq!(
            native::execute(terminal.path(), session, &script, false, None).await?,
            "ready"
        );
        assert!(!active(terminal.path(), session));
        Ok(())
    }

    #[tokio::test]
    async fn lost_response_never_reopens_or_replays() {
        let (a, mut b) = tokio::io::duplex(1024);
        let client = Client {
            root: PathBuf::new(),
            session: String::new(),
            stream: tokio::sync::Mutex::new(Some(Box::new(a))),
        };
        let input = json!({"code":"return 1"});
        let peer = tokio::spawn(async move {
            let len = b.read_u32().await.unwrap() as usize;
            b.read_exact(&mut vec![0; len]).await.unwrap();
        });
        let err = client.run(&input, None).await.unwrap_err();
        assert_eq!(classify_failure(&err), Some(BrowserFailure::OutcomeUnknown));
        assert!(client
            .run(&input, None)
            .await
            .unwrap_err()
            .to_string()
            .contains("no script sent"));
        peer.await.unwrap();
    }
}
