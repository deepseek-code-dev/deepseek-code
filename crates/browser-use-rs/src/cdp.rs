//! The single native CDP driver: chromiumoxide 0.9.1 over a loopback WebSocket.
//!
//! Only typed-free raw commands chosen in this crate are sent. Nothing here
//! accepts a method name from a script.

use anyhow::{Context, Result};
use chromiumoxide::cdp::browser_protocol::page::EventJavascriptDialogOpening;
use chromiumoxide::cdp::browser_protocol::target::EventTargetCreated;
use chromiumoxide::handler::HandlerConfig;
use chromiumoxide::{Browser, Page};
use chromiumoxide_types::{Command, Method, MethodId};
use futures::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A CDP command whose method is a constant of this crate.
#[derive(Debug, Clone)]
pub(crate) struct Raw {
    method: &'static str,
    params: Value,
}

impl Serialize for Raw {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.params.serialize(serializer)
    }
}

impl Method for Raw {
    fn identifier(&self) -> MethodId {
        Cow::Borrowed(self.method)
    }
}

impl Command for Raw {
    type Response = Value;
}

/// Something the page did on its own that a script result should mention.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Notice {
    pub kind: &'static str,
    pub detail: String,
    /// What the host did about it, for dialogs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<&'static str>,
}

/// The CDP connection to one owned Chrome and its one controlled page.
pub(crate) struct Driver {
    pub(crate) browser: Browser,
    pub(crate) page: Page,
    handler: tokio::task::JoinHandle<()>,
    watchers: Vec<tokio::task::JoinHandle<()>>,
    pub(crate) notices: Arc<Mutex<Vec<Notice>>>,
}

fn bounded(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

impl Driver {
    pub(crate) async fn connect(ws_url: &str) -> Result<Self> {
        anyhow::ensure!(
            ws_url.starts_with("ws://127.0.0.1:"),
            "Refusing a non-loopback CDP address"
        );
        let config = HandlerConfig {
            // Certificate errors must stay visible to the page, as in a normal browser.
            ignore_https_errors: false,
            request_timeout: Duration::from_secs(120),
            ..HandlerConfig::default()
        };
        let (browser, mut handler) = Browser::connect_with_config(ws_url, config)
            .await
            .context("Cannot attach to the owned Chrome")?;
        let handler = tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                if event.is_err() {
                    // Individual message errors do not end the connection.
                    continue;
                }
            }
        });
        // Downloads never land on disk silently.
        browser
            .execute(Raw {
                method: "Browser.setDownloadBehavior",
                params: json!({"behavior":"deny"}),
            })
            .await
            .context("Cannot set the download policy")?;
        let page = match browser.pages().await?.into_iter().next() {
            Some(page) => page,
            None => browser.new_page("about:blank").await?,
        };
        let notices: Arc<Mutex<Vec<Notice>>> = Arc::default();
        let mut watchers = Vec::new();
        // An open dialog blocks every renderer command, so it is answered at
        // once, outside any script, and reported with the next result.
        let mut dialogs = page
            .event_listener::<EventJavascriptDialogOpening>()
            .await?;
        let dialog_page = page.clone();
        let dialog_notes = notices.clone();
        watchers.push(tokio::spawn(async move {
            while let Some(event) = dialogs.next().await {
                let kind = format!("{:?}", event.r#type).to_ascii_lowercase();
                let accept = kind == "alert";
                let _ = dialog_page
                    .execute(Raw {
                        method: "Page.handleJavaScriptDialog",
                        params: json!({"accept": accept}),
                    })
                    .await;
                dialog_notes.lock().unwrap().push(Notice {
                    kind: "dialog",
                    detail: format!("{kind}: {}", bounded(&event.message, 200)),
                    action: Some(if accept { "accepted" } else { "dismissed" }),
                });
            }
        }));
        let mut targets = browser.event_listener::<EventTargetCreated>().await?;
        let own = page.target_id().clone();
        let popup_notes = notices.clone();
        watchers.push(tokio::spawn(async move {
            while let Some(event) = targets.next().await {
                let info = &event.target_info;
                if info.opener_id.as_ref() == Some(&own) {
                    popup_notes.lock().unwrap().push(Notice {
                        kind: "popup",
                        detail: "the page opened a new tab or window; native Browser v1 keeps controlling the original page".into(),
                        action: None,
                    });
                }
            }
        }));
        Ok(Self {
            browser,
            page,
            handler,
            watchers,
            notices,
        })
    }

    pub(crate) async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        Ok(self.page.execute(Raw { method, params }).await?.result)
    }

    pub(crate) fn take_notices(&self) -> Vec<Notice> {
        std::mem::take(&mut *self.notices.lock().unwrap())
    }

    pub(crate) fn connected(&self) -> bool {
        !self.handler.is_finished()
    }

    pub(crate) async fn close(mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(3), self.browser.close()).await;
        for watcher in self.watchers.drain(..) {
            watcher.abort();
        }
        self.handler.abort();
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        for watcher in &self.watchers {
            watcher.abort();
        }
        self.handler.abort();
    }
}
