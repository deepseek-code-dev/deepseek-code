//! The single native CDP driver: chromiumoxide 0.9.1 over a loopback WebSocket.
//!
//! Only typed-free raw commands chosen in this crate are sent. Nothing here
//! accepts a method name from a script.

use anyhow::{Context, Result};
use chromiumoxide::cdp::browser_protocol::page::EventJavascriptDialogOpening;
use chromiumoxide::cdp::browser_protocol::target::{CreateTargetParams, EventTargetCreated, EventTargetDestroyed};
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
    pub(crate) method: &'static str,
    pub(crate) params: Value,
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

/// What closing the controlled page may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ownership {
    /// This host launched the browser: close ends it.
    Browser,
    /// This host opened the tab in someone else's browser: close closes the tab only.
    Tab,
    /// An existing page of someone else's browser: close only detaches.
    Attached,
}

/// The CDP connection to one browser and the one page this host controls.
pub(crate) struct Driver {
    pub(crate) browser: Browser,
    pub(crate) page: Page,
    pub(crate) ownership: Ownership,
    handler: tokio::task::JoinHandle<()>,
    pub(crate) watchers: Vec<tokio::task::JoinHandle<()>>,
    pub(crate) notices: Arc<Mutex<Vec<Notice>>>,
    pub(crate) extras: Arc<crate::page::extras::Extras>,
    /// The session's URL variables, shared with the page wrapper.
    pub(crate) mask: Arc<Mutex<crate::privacy::UrlMask>>,
    /// The browser's WebSocket address, for the frame connection.
    ws_url: String,
    /// A second connection for frames in their own process, opened on first use.
    flat: tokio::sync::Mutex<Option<Arc<crate::flat::Flat>>>,
    /// Set when the controlled tab is closed (by the page or the user).
    pub(crate) gone: Arc<std::sync::atomic::AtomicBool>,
    /// Who may use which tab of a persistent profile's Chrome.
    pub(crate) share: Option<Arc<crate::share::Share>>,
}

fn bounded(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

impl Driver {
    /// Connects to `ws_url` and takes the page that `target` names. The
    /// address was validated by the caller (launch or host configuration).
    pub(crate) async fn connect(
        ws_url: &str,
        target: Target,
        share: Option<Arc<crate::share::Share>>,
    ) -> Result<Self> {
        let config = HandlerConfig {
            // Certificate errors must stay visible to the page, as in a normal browser.
            ignore_https_errors: false,
            request_timeout: Duration::from_secs(120),
            ..HandlerConfig::default()
        };
        let (browser, mut handler) = Browser::connect_with_config(ws_url, config)
            .await
            .context("Cannot attach to the browser's CDP endpoint")?;
        let handler = tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                if event.is_err() {
                    // Individual message errors do not end the connection.
                    continue;
                }
            }
        });
        let (page, ownership) = match target {
            Target::Launched => {
                // Downloads never land on disk silently. Only in a browser this
                // host owns: the setting is browser-wide.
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
                (page, Ownership::Browser)
            }
            Target::NewTab => (browser.new_page("about:blank").await?, Ownership::Tab),
            Target::NewWindow => {
                // A tab behind another task's tab would be hidden and slow.
                let mut params = CreateTargetParams::new("about:blank");
                params.new_window = Some(true);
                (browser.new_page(params).await?, Ownership::Tab)
            }
            Target::Existing(id) => (find_page(&browser, &id).await?, Ownership::Attached),
        };
        let mut driver = Self {
            browser,
            page,
            ownership,
            handler,
            watchers: Vec::new(),
            notices: Arc::default(),
            extras: Arc::default(),
            mask: Arc::default(),
            ws_url: ws_url.to_owned(),
            flat: tokio::sync::Mutex::default(),
            gone: Arc::default(),
            share,
        };
        driver.watch().await?;
        Ok(driver)
    }

    /// Answers dialogs of the controlled page and notes the tabs it opens.
    async fn watch(&mut self) -> Result<()> {
        if let Some(share) = &self.share {
            share.note(&self.target_id());
        }
        for watcher in self.watchers.drain(..) {
            watcher.abort();
        }
        // An open dialog blocks every renderer command, so it is answered at
        // once, outside any script, and reported with the next result.
        let mut dialogs = self
            .page
            .event_listener::<EventJavascriptDialogOpening>()
            .await?;
        let dialog_page = self.page.clone();
        let dialog_notes = self.notices.clone();
        let dialog_extras = self.extras.clone();
        self.watchers.push(tokio::spawn(async move {
            while let Some(event) = dialogs.next().await {
                let kind = format!("{:?}", event.r#type).to_ascii_lowercase();
                // Alerts are accepted; the rest as the script chose (dismissed by default).
                let policy = dialog_extras.dialog_policy.lock().unwrap().clone();
                let (accept, text) = match kind.as_str() {
                    "alert" => (true, None),
                    "confirm" => (policy.confirm, None),
                    "prompt" => (policy.prompt.is_some(), policy.prompt.clone()),
                    _ => (policy.beforeunload, None),
                };
                let mut params = json!({"accept": accept});
                if let Some(text) = text {
                    params["promptText"] = json!(text);
                }
                let _ = dialog_page
                    .execute(Raw {
                        method: "Page.handleJavaScriptDialog",
                        params,
                    })
                    .await;
                dialog_extras.note_dialog(
                    &kind,
                    &event.message,
                    if accept { "accepted" } else { "dismissed" },
                );
                dialog_notes.lock().unwrap().push(Notice {
                    kind: "dialog",
                    detail: format!("{kind}: {}", bounded(&event.message, 200)),
                    action: Some(if accept { "accepted" } else { "dismissed" }),
                });
            }
        }));
        let mut targets = self.browser.event_listener::<EventTargetCreated>().await?;
        let own = self.page.target_id().clone();
        let popup_notes = self.notices.clone();
        let popup_extras = self.extras.clone();
        self.watchers.push(tokio::spawn(async move {
            while let Some(event) = targets.next().await {
                if event.target_info.opener_id.as_ref() == Some(&own) {
                    popup_extras
                        .popups
                        .lock()
                        .unwrap()
                        .push(event.target_info.target_id.inner().clone());
                    popup_notes.lock().unwrap().push(Notice {
                        kind: "popup",
                        detail: "the page opened a new tab or window; the native Browser keeps controlling the original page (browserUse.waitForPopup() switches to it)".into(),
                        action: None,
                    });
                }
            }
        }));
        self.gone.store(false, std::sync::atomic::Ordering::SeqCst);
        let mut destroyed = self.browser.event_listener::<EventTargetDestroyed>().await?;
        let own = self.page.target_id().clone();
        let gone = self.gone.clone();
        self.watchers.push(tokio::spawn(async move {
            while let Some(event) = destroyed.next().await {
                if event.target_id == own {
                    gone.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }));
        self.watch_extras().await
    }

    pub(crate) fn ws_url(&self) -> &str {
        &self.ws_url
    }

    pub(crate) fn tab_gone(&self) -> bool {
        self.gone.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A browser-level command (not tied to the controlled page).
    pub(crate) async fn browser_call(&self, method: &'static str, params: Value) -> Result<Value> {
        Ok(self.browser.execute(Raw { method, params }).await?.result)
    }

    /// Sends a command for the controlled page. While an operation acts
    /// inside a frame that runs in its own process, the commands that read or
    /// change documents (Runtime, DOM, isolated worlds) go to that frame's
    /// session; input, navigation and screenshots stay with the page.
    pub(crate) async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        let framed = method.starts_with("Runtime.")
            || method.starts_with("DOM.")
            || method == "Page.createIsolatedWorld"
            || method == "Page.getFrameTree";
        if framed {
            let session = self
                .extras
                .scope
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|scope| scope.session.clone());
            if let Some(session) = session {
                return self.flat().await?.call(Some(&session), method, params).await;
            }
        }
        Ok(self.page.execute(Raw { method, params }).await?.result)
    }

    /// The frame connection, opened (again) when needed.
    pub(crate) async fn flat(&self) -> Result<Arc<crate::flat::Flat>> {
        let mut slot = self.flat.lock().await;
        if let Some(flat) = slot.as_ref().filter(|f| f.alive()) {
            return Ok(flat.clone());
        }
        let flat = Arc::new(crate::flat::Flat::connect(&self.ws_url).await?);
        *slot = Some(flat.clone());
        Ok(flat)
    }

    /// Whether this task moves freely among tabs of its own: in a browser it
    /// launched, or as a guest in another task's browser.
    pub(crate) fn has_own_tabs(&self) -> bool {
        self.ownership == Ownership::Browser || self.is_guest()
    }

    pub(crate) fn is_guest(&self) -> bool {
        self.share.as_ref().is_some_and(|share| share.is_guest())
    }

    /// Opens a blank tab of this task and returns its ID.
    pub(crate) async fn create_tab(&self) -> Result<String> {
        let mut params = json!({"url": "about:blank"});
        // Without this it could land in the window of another task.
        if self.share.as_ref().is_some_and(|share| share.is_guest() || share.has_guests()) {
            params["newWindow"] = json!(true);
        }
        let created = self.browser_call("Target.createTarget", params).await?;
        Ok(created["targetId"].as_str().unwrap_or_default().to_owned())
    }

    /// Closes every tab of this task and leaves the browser to the others.
    pub(crate) async fn leave(self) {
        let close = async {
            if let Ok(Value::Array(tabs)) = self.targets().await {
                for tab in tabs {
                    let _ = self
                        .browser_call("Target.closeTarget", json!({"targetId": tab["targetId"]}))
                        .await;
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), close).await;
    }

    /// The browser's page targets: ID, type, title and URL without query.
    /// Those of other tasks on a shared profile are left out.
    pub(crate) async fn targets(&self) -> Result<Value> {
        let reply = self
            .browser
            .execute(Raw {
                method: "Target.getTargets",
                params: json!({}),
            })
            .await?
            .result;
        let own = self.page.target_id().inner().clone();
        let infos = reply["targetInfos"].as_array().map_or(&[][..], Vec::as_slice);
        let mine = self.share.as_ref().map(|share| share.mine(infos));
        let list: Vec<Value> = infos
            .iter()
            .filter(|t| mine.as_ref().is_none_or(|ids| t["targetId"].as_str().is_some_and(|id| ids.contains(id))))
            .filter(|t| matches!(t["type"].as_str(), Some("page" | "webview")))
            .map(|t| {
                json!({
                    "targetId": t["targetId"],
                    "type": t["type"],
                    "title": bounded(t["title"].as_str().unwrap_or_default(), 120),
                    "url": self.show_url(t["url"].as_str().unwrap_or_default()),
                    "current": t["targetId"].as_str() == Some(own.as_str()),
                })
            })
            .collect();
        Ok(Value::Array(list))
    }

    /// Switches to another existing page of the same browser. The previous
    /// page is left as it is, except a tab this host opened, which is closed.
    pub(crate) async fn use_target(&mut self, id: &str) -> Result<()> {
        if self.share.is_some() {
            let tabs = self.targets().await?;
            anyhow::ensure!(
                tabs.as_array().into_iter().flatten().any(|t| t["targetId"] == id),
                "No tab of this task has that target ID; list them with browserUse.targets()"
            );
        }
        self.use_target_keeping(id, false).await
    }

    /// Like [`Self::use_target`]; with `keep`, a tab this host opened stays
    /// open (for following a popup it opened).
    pub(crate) async fn use_target_keeping(&mut self, id: &str, keep: bool) -> Result<()> {
        let page = find_page(&self.browser, id).await?;
        let previous = std::mem::replace(&mut self.page, page);
        if self.ownership == Ownership::Tab && !keep && !self.is_guest() {
            let _ = previous.close().await;
        }
        if !self.has_own_tabs() {
            self.ownership = Ownership::Attached;
        }
        self.watch().await
    }

    /// The CDP target id of the controlled page.
    pub(crate) fn target_id(&self) -> String {
        self.page.target_id().inner().clone()
    }

    /// Leaves a tab this host opened open when it closes: closing then only
    /// detaches. A browser this host launched still ends with it.
    pub(crate) fn keep_tab(&mut self) {
        if self.ownership == Ownership::Tab {
            self.ownership = Ownership::Attached;
        }
    }

    pub(crate) fn take_notices(&self) -> Vec<Notice> {
        std::mem::take(&mut *self.notices.lock().unwrap())
    }

    pub(crate) fn connected(&self) -> bool {
        !self.handler.is_finished()
    }

    /// Ends what this host owns: the browser it launched, or the tab it
    /// opened. An attached page is only detached.
    pub(crate) async fn close(mut self) {
        if self.is_guest() && self.ownership == Ownership::Tab {
            return self.leave().await;
        }
        match self.ownership {
            Ownership::Browser => {
                let _ = tokio::time::timeout(Duration::from_secs(3), self.browser.close()).await;
            }
            Ownership::Tab => {
                let _ =
                    tokio::time::timeout(Duration::from_secs(3), self.page.clone().close()).await;
            }
            Ownership::Attached => {}
        }
        for watcher in self.watchers.drain(..) {
            watcher.abort();
        }
        self.handler.abort();
    }
}

/// Sends one browser-level command over its own short connection, then
/// disconnects. Used for a browser this host started and keeps running.
pub(crate) async fn browser_command(
    ws_url: &str,
    method: &'static str,
    params: Value,
) -> Result<Value> {
    let config = HandlerConfig {
        ignore_https_errors: false,
        request_timeout: Duration::from_secs(10),
        ..HandlerConfig::default()
    };
    let (browser, mut handler) = Browser::connect_with_config(ws_url, config)
        .await
        .context("Cannot attach to the browser's CDP endpoint")?;
    let pump = tokio::spawn(async move { while handler.next().await.is_some() {} });
    let result = browser.execute(Raw { method, params }).await;
    pump.abort();
    result.map(|reply| reply.result).map_err(Into::into)
}

/// Which page to control after connecting.
pub(crate) enum Target {
    Launched,
    NewTab,
    /// A window of its own in another task's browser.
    NewWindow,
    Existing(String),
}

async fn find_page(browser: &Browser, id: &str) -> Result<Page> {
    anyhow::ensure!(
        !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric()),
        "Invalid target ID"
    );
    // Targets attach in the background; give a fresh connection a moment.
    for _ in 0..20 {
        if let Some(page) = browser
            .pages()
            .await?
            .into_iter()
            .find(|p| p.target_id().inner() == id)
        {
            return Ok(page);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    anyhow::bail!("No page with that target ID; list them with browserUse.targets()")
}

impl Drop for Driver {
    fn drop(&mut self) {
        for watcher in &self.watchers {
            watcher.abort();
        }
        self.handler.abort();
    }
}
