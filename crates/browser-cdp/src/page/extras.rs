//! What the page does beyond single actions: dialogs a script answers,
//! popups, network requests and responses, routes, cookies, downloads, PDF,
//! drag and drop, frames and key combinations.

use super::{bounded, cdp_failed, OpError, OpResult, Spec};
use crate::cdp::{Driver, Raw};
use futures::StreamExt;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NET_LOG: usize = 1000;
const BODY_LIMIT: usize = 2 * 1024 * 1024;

/// How the host answers the page's dialogs. Alerts are always accepted.
#[derive(Clone, Debug, Default)]
pub(crate) struct DialogPolicy {
    pub(crate) confirm: bool,
    /// Accept prompts with this text; dismiss them when `None`.
    pub(crate) prompt: Option<String>,
    pub(crate) beforeunload: bool,
}

/// One request rule set by `page.route`.
#[derive(Clone, Debug)]
pub(crate) struct Route {
    pub(crate) pattern: UrlPattern,
    pub(crate) key: String,
    pub(crate) action: Value,
}

/// The frame scripts are acting in, for the current operation.
#[derive(Clone, Debug)]
pub(crate) struct Scope {
    pub(crate) frame_id: String,
    /// Where the frame's viewport starts in the top page.
    pub(crate) offset: (f64, f64),
    /// The flat session of the process the frame runs in, when that is not
    /// the page's own.
    pub(crate) session: Option<String>,
    /// Where that process's own viewport starts in the top page: positions
    /// it reports are relative to it.
    pub(crate) base: (f64, f64),
    /// What keeps a person from using the frame (an open modal dialog of
    /// the page around it), if anything.
    pub(crate) blocked: Option<String>,
    /// The `<iframe>` element, as an object of `parent` (or of the page).
    pub(crate) owner: String,
    pub(crate) parent: Option<Arc<Scope>>,
}

/// Shared state that the page's event watchers fill.
#[derive(Default)]
pub(crate) struct Extras {
    pub(crate) dialog_policy: Mutex<DialogPolicy>,
    pub(crate) dialogs: Mutex<VecDeque<Value>>,
    pub(crate) popups: Mutex<Vec<String>>,
    /// The page's console messages and uncaught errors (bounded).
    console: Mutex<VecDeque<Value>>,
    popups_taken: AtomicUsize,
    net: Mutex<VecDeque<Value>>,
    seq: AtomicU64,
    pub(crate) routes: Mutex<Vec<Route>>,
    fetch_on: AtomicBool,
    downloads: Mutex<Vec<Value>>,
    pub(crate) download_dir: Mutex<Option<PathBuf>>,
    pub(crate) scope: Mutex<Option<Scope>>,
    pub(crate) refs: Mutex<super::snapshot::Refs>,
    /// The last whole-page snapshot, the base of the next diff.
    pub(crate) baseline: Mutex<Option<super::snapshot::Baseline>>,
    /// Time spent waiting for elements to become actionable.
    pub(crate) locator_wait_ms: AtomicU64,
}

// Inspect only the last same-origin login POST in this script. A response
// alone (including one for a request from an earlier turn) is not evidence.
fn login_rejected(net: &VecDeque<Value>, since: u64, origin: &str) -> bool {
    let recent = || net.iter().rev().filter(|e| e["seq"].as_u64() > Some(since));
    let Some(req) = recent().find(|e| {
        e["kind"] == "request"
            && e["method"] == "POST"
            && e["id"].is_string()
            && matches!(e["resourceType"].as_str(), Some("XHR" | "Fetch"))
            && e["url"]
                .as_str()
                .and_then(|s| url::Url::parse(s).ok())
                .is_some_and(|url| {
                    matches!(url.scheme(), "http" | "https")
                        && url.origin().ascii_serialization() == origin
                        && matches!(
                            url.path().trim_end_matches('/').rsplit('/').next(),
                            Some("login" | "signin" | "sign-in")
                        )
                })
    }) else {
        return false;
    };
    recent()
        .find(|e| e["kind"] == "response" && e["id"] == req["id"])
        .is_some_and(|res| {
            res["url"] == req["url"] && matches!(res["status"].as_f64(), Some(403.0 | 429.0))
        })
}

#[test]
fn login_rejection_requires_recent_matching_same_origin_post() {
    let origin = "https://example.test";
    let url = "https://example.test/api/login?ignored=private";
    let mut net = VecDeque::from([
        json!({"seq":1,"id":"a","kind":"request","method":"POST","resourceType":"Fetch","url":url}),
        json!({"seq":2,"id":"a","kind":"response","status":403,"url":url}),
    ]);
    assert!(login_rejected(&net, 0, origin));
    net[1]["status"] = json!(429.0);
    assert!(login_rejected(&net, 0, origin));
    assert!(!login_rejected(&net, 1, origin));
    assert!(!login_rejected(&net, 0, "https://other.test"));
    for (i, key, value) in [
        (0, "method", json!("GET")),
        (1, "id", json!("b")),
        (1, "status", json!(200)),
        (1, "url", json!(origin)),
    ] {
        let mut other = net.clone();
        other[i][key] = value;
        assert!(!login_rejected(&other, 0, origin));
    }
    for e in &mut net {
        e["url"] = json!("https://example.test/analytics?name=login");
    }
    assert!(!login_rejected(&net, 0, origin));
}

impl Extras {
    fn next(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn log(&self, mut entry: Value) {
        entry["seq"] = json!(self.next());
        let mut net = self.net.lock().unwrap();
        if net.len() >= NET_LOG {
            net.pop_front();
        }
        net.push_back(entry);
    }

    pub(crate) fn note_dialog(&self, kind: &str, message: &str, action: &str) {
        let mut dialogs = self.dialogs.lock().unwrap();
        if dialogs.len() >= 20 {
            dialogs.pop_front();
        }
        let seq = self.next();
        dialogs.push_back(json!({"seq": seq, "type": kind, "message": bounded(message, 500), "action": action}));
    }

    fn note_console(&self, entry: Value) {
        let mut console = self.console.lock().unwrap();
        if console.len() >= 200 {
            console.pop_front();
        }
        let mut entry = entry;
        entry["seq"] = json!(self.next());
        console.push_back(entry);
    }
}

/// The text of console arguments, without object contents.
fn console_text(args: &[Value]) -> String {
    let parts: Vec<String> = args
        .iter()
        .map(|a| match &a["value"] {
            Value::String(text) => text.clone(),
            Value::Null => a["description"].as_str().or(a["type"].as_str()).unwrap_or_default().to_owned(),
            other => other.to_string(),
        })
        .collect();
    bounded(&parts.join(" "), 300)
}

/// A URL condition: exact, glob (`*` within a path segment, `**` across)
/// or regular expression.
#[derive(Clone, Debug)]
pub(crate) enum UrlPattern {
    Exact(String),
    Regex(regex::Regex),
}

impl UrlPattern {
    pub(crate) fn parse(value: &Value) -> OpResult<Self> {
        let invalid = |m: &str| OpError::not_sent("invalid_argument", m.to_owned());
        if let Some(text) = value.as_str() {
            return Self::parse(&if text.contains('*') {
                json!({"glob": text})
            } else {
                json!({"exact": text})
            });
        }
        if let Some(exact) = value["exact"].as_str() {
            return Ok(Self::Exact(exact.to_owned()));
        }
        let source = if let Some(glob) = value["glob"].as_str() {
            let body: Vec<String> = glob
                .split("**")
                .map(|part| {
                    part.split('*')
                        .map(regex::escape)
                        .collect::<Vec<_>>()
                        .join("[^/]*")
                })
                .collect();
            format!("^{}$", body.join(".*"))
        } else if let Some(source) = value["regex"]["source"].as_str() {
            let flags = value["regex"]["flags"].as_str().unwrap_or("");
            let mut inline = String::new();
            for f in flags.chars() {
                match f {
                    'i' => inline.push('i'),
                    'm' => inline.push('m'),
                    's' => inline.push('s'),
                    'g' | 'u' | 'y' | 'd' | 'v' => {}
                    _ => return Err(invalid("unknown RegExp flag")),
                }
            }
            if inline.is_empty() {
                source.to_owned()
            } else {
                format!("(?{inline}){source}")
            }
        } else {
            return Err(invalid(
                "a URL pattern is a string, a glob with * or **, or a RegExp",
            ));
        };
        if source.len() > 2000 {
            return Err(invalid("the URL pattern is too long"));
        }
        regex::Regex::new(&source).map(Self::Regex).map_err(|_| {
            invalid("the URL pattern is not a regular expression this host understands")
        })
    }

    pub(crate) fn matches(&self, url: &str) -> bool {
        match self {
            Self::Exact(text) => text == url,
            Self::Regex(re) => re.is_match(url),
        }
    }
}

fn key_of(value: &Value) -> String {
    value.to_string()
}

impl Driver {
    /// Watches the controlled page's network, interception and downloads.
    pub(crate) async fn watch_extras(&mut self) -> anyhow::Result<()> {
        use chromiumoxide::cdp::browser_protocol::browser::{
            EventDownloadProgress, EventDownloadWillBegin,
        };
        use chromiumoxide::cdp::browser_protocol::fetch::EventRequestPaused;
        use chromiumoxide::cdp::browser_protocol::network::{
            EventLoadingFailed, EventLoadingFinished, EventRequestWillBeSent, EventResponseReceived,
        };
        let _ = self.call("Network.enable", json!({})).await;
        {
            use chromiumoxide::cdp::js_protocol::runtime::{EventConsoleApiCalled, EventExceptionThrown};
            let extras = self.extras.clone();
            let mut logs = self.page.event_listener::<EventConsoleApiCalled>().await?;
            let mut errors = self.page.event_listener::<EventExceptionThrown>().await?;
            self.watchers.push(tokio::spawn(async move {
                loop {
                    tokio::select! {
                        Some(e) = logs.next() => {
                            let e = serde_json::to_value(&*e).unwrap_or_default();
                            let args = e["args"].as_array().cloned().unwrap_or_default();
                            extras.note_console(json!({"kind": "console", "level": e["type"], "text": console_text(&args)}));
                        }
                        Some(e) = errors.next() => {
                            let e = serde_json::to_value(&*e).unwrap_or_default();
                            let d = &e["exceptionDetails"];
                            let text = d["exception"]["description"].as_str().or(d["text"].as_str()).unwrap_or("error");
                            extras.note_console(json!({"kind": "pageerror", "text": bounded(text.lines().next().unwrap_or(text), 300)}));
                        }
                        else => break,
                    }
                }
            }));
        }
        let extras = self.extras.clone();
        let mut requests = self.page.event_listener::<EventRequestWillBeSent>().await?;
        let mut responses = self.page.event_listener::<EventResponseReceived>().await?;
        let mut finished = self.page.event_listener::<EventLoadingFinished>().await?;
        let mut failed = self.page.event_listener::<EventLoadingFailed>().await?;
        self.watchers.push(tokio::spawn(async move {
            loop {
                let entry = tokio::select! {
                    Some(e) = requests.next() => {
                        let e = serde_json::to_value(&*e).unwrap_or_default();
                        json!({"kind": "request", "id": e["requestId"], "url": e["request"]["url"], "method": e["request"]["method"], "resourceType": e["type"]})
                    }
                    Some(e) = responses.next() => {
                        let e = serde_json::to_value(&*e).unwrap_or_default();
                        json!({"kind": "response", "id": e["requestId"], "url": e["response"]["url"], "status": e["response"]["status"], "statusText": e["response"]["statusText"], "mime": e["response"]["mimeType"], "resourceType": e["type"]})
                    }
                    Some(e) = finished.next() => json!({"kind": "finished", "id": serde_json::to_value(&e.request_id).unwrap_or_default()}),
                    Some(e) = failed.next() => json!({"kind": "failed", "id": serde_json::to_value(&e.request_id).unwrap_or_default(), "error": bounded(&e.error_text, 200)}),
                    else => break,
                };
                extras.log(entry);
            }
        }));
        let extras = self.extras.clone();
        let page = self.page.clone();
        let mut paused = self.page.event_listener::<EventRequestPaused>().await?;
        self.watchers.push(tokio::spawn(async move {
            while let Some(event) = paused.next().await {
                let e = serde_json::to_value(&*event).unwrap_or_default();
                let url = e["request"]["url"].as_str().unwrap_or_default().to_owned();
                let id = e["requestId"].clone();
                let action = extras
                    .routes
                    .lock()
                    .unwrap()
                    .iter()
                    .rev()
                    .find(|r| r.pattern.matches(&url))
                    .map(|r| r.action.clone());
                let (method, params) = route_reply(&id, action.as_ref());
                let _ = page.execute(Raw { method, params }).await;
            }
        }));
        // Downloads are browser-wide; only those this host allowed arrive.
        let extras = self.extras.clone();
        let mut begins = self
            .browser
            .event_listener::<EventDownloadWillBegin>()
            .await?;
        let mut progress = self
            .browser
            .event_listener::<EventDownloadProgress>()
            .await?;
        self.watchers.push(tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(e) = begins.next() => {
                        let seq = extras.next();
                        extras.downloads.lock().unwrap().push(json!({"seq": seq, "guid": e.guid, "url": e.url, "suggestedFilename": e.suggested_filename, "state": "inProgress"}));
                    }
                    Some(e) = progress.next() => {
                        let state = serde_json::to_value(&e.state).unwrap_or_default();
                        let mut list = extras.downloads.lock().unwrap();
                        if let Some(d) = list.iter_mut().find(|d| d["guid"] == e.guid.as_str()) {
                            d["state"] = state.clone();
                            d["bytes"] = json!(e.received_bytes as u64);
                            if state == "completed" {
                                if let Some(dir) = extras.download_dir.lock().unwrap().clone() {
                                    let from = dir.join(&e.guid);
                                    let wanted = crate::clean_name(d["suggestedFilename"].as_str().unwrap_or("download")).unwrap_or_else(|| "download".into());
                                    let mut target = dir.join(&wanted);
                                    let mut n = 1;
                                    while target.exists() {
                                        let (stem, ext) = match wanted.rsplit_once('.') {
                                            Some((s, e)) => (s.to_owned(), format!(".{e}")),
                                            None => (wanted.clone(), String::new()),
                                        };
                                        target = dir.join(format!("{stem} ({n}){ext}"));
                                        n += 1;
                                    }
                                    let path = if std::fs::rename(&from, &target).is_ok() { target } else { from };
                                    d["path"] = json!(path);
                                }
                            }
                        }
                    }
                    else => break,
                }
            }
        }));
        Ok(())
    }

    /// browserUse.events(): what the page did since `since`, oldest first:
    /// console messages, uncaught errors, requests, responses, failed
    /// requests, dialogs and downloads. Addresses are masked; no headers,
    /// bodies or cookies.
    pub(crate) fn events(&self, types: &[String], since: u64, limit: usize) -> Value {
        let wants = |t: &str| types.is_empty() || types.iter().any(|w| w == t);
        let mut out: Vec<Value> = Vec::new();
        for e in self.extras.console.lock().unwrap().iter() {
            let kind = e["kind"].as_str().unwrap_or("console");
            if e["seq"].as_u64().unwrap_or(0) > since && wants(kind) {
                out.push(e.clone());
            }
        }
        {
            let net = self.extras.net.lock().unwrap();
            let url_of = |id: &Value| {
                net.iter()
                    .find(|r| r["kind"] == "request" && &r["id"] == id)
                    .and_then(|r| r["url"].as_str())
                    .unwrap_or_default()
                    .to_owned()
            };
            for e in net.iter().filter(|e| e["seq"].as_u64().unwrap_or(0) > since) {
                let item = match e["kind"].as_str() {
                    Some("request") if wants("request") => json!({"kind": "request", "seq": e["seq"], "method": e["method"], "url": self.show_url(e["url"].as_str().unwrap_or_default()), "resourceType": e["resourceType"]}),
                    Some("response") if wants("response") => json!({"kind": "response", "seq": e["seq"], "status": e["status"], "url": self.show_url(e["url"].as_str().unwrap_or_default()), "resourceType": e["resourceType"]}),
                    Some("failed") if wants("requestfailed") => json!({"kind": "requestfailed", "seq": e["seq"], "error": e["error"], "url": self.show_url(&url_of(&e["id"]))}),
                    _ => continue,
                };
                out.push(item);
            }
        }
        if wants("dialog") {
            for d in self.extras.dialogs.lock().unwrap().iter() {
                if d["seq"].as_u64().unwrap_or(0) > since {
                    let mut d = d.clone();
                    d["kind"] = json!("dialog");
                    out.push(d);
                }
            }
        }
        if wants("download") {
            for d in self.extras.downloads.lock().unwrap().iter() {
                if d["seq"].as_u64().unwrap_or(0) > since {
                    out.push(json!({"kind": "download", "seq": d["seq"], "state": d["state"], "suggestedFilename": d["suggestedFilename"], "url": self.show_url(d["url"].as_str().unwrap_or_default())}));
                }
            }
        }
        out.sort_by_key(|e| e["seq"].as_u64().unwrap_or(0));
        let total = out.len();
        let skipped = total.saturating_sub(limit);
        let list: Vec<Value> = out.into_iter().skip(skipped).collect();
        let mut reply = json!({"events": list, "next": self.extras.seq.load(Ordering::SeqCst)});
        if skipped > 0 {
            reply["omitted"] = json!(skipped);
        }
        reply
    }

    // ---- network ----

    pub(crate) fn network_mark(&self) -> Value {
        json!(self.extras.seq.load(Ordering::SeqCst))
    }

    pub(crate) fn login_rejected_since(&self, since: u64, origin: &str) -> bool {
        login_rejected(&self.extras.net.lock().unwrap(), since, origin)
    }

    /// The first request or response after `since` whose URL matches.
    pub(crate) async fn wait_network(
        &self,
        kind: &str,
        pattern: &UrlPattern,
        since: u64,
        timeout: Duration,
    ) -> OpResult<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let found = {
                let net = self.extras.net.lock().unwrap();
                net.iter()
                    .find(|e| {
                        e["kind"] == kind
                            && e["seq"].as_u64().unwrap_or(0) > since
                            && pattern.matches(e["url"].as_str().unwrap_or_default())
                    })
                    .cloned()
                    .map(|mut e| {
                        if kind == "response" {
                            let method = net
                                .iter()
                                .find(|r| r["kind"] == "request" && r["id"] == e["id"])
                                .map(|r| r["method"].clone())
                                .unwrap_or(Value::Null);
                            e["method"] = method;
                            let status = e["status"].as_u64().unwrap_or(0);
                            e["ok"] = json!((200..300).contains(&status));
                        }
                        e
                    })
            };
            if let Some(mut found) = found {
                if let Value::Object(map) = &mut found {
                    map.remove("seq");
                    map.remove("kind");
                    if let Some(id) = map.remove("id") {
                        map.insert("requestId".into(), id);
                    }
                }
                return Ok(found);
            }
            if Instant::now() >= deadline {
                return Err(OpError::failed(
                    "timeout",
                    format!("no matching {kind} within {} ms; start the wait before the action that causes it: const r = page.waitFor{}(…); await …click(); await r", timeout.as_millis(), if kind == "response" { "Response" } else { "Request" }),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The body of a response this page received, once it has loaded.
    pub(crate) async fn response_body(&self, id: &Value, timeout: Duration) -> OpResult<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let state = {
                let net = self.extras.net.lock().unwrap();
                net.iter()
                    .rev()
                    .find(|e| {
                        e["id"] == *id && matches!(e["kind"].as_str(), Some("finished" | "failed"))
                    })
                    .map(|e| e["kind"].as_str().unwrap_or_default().to_owned())
            };
            match state.as_deref() {
                Some("finished") => break,
                Some(_) => {
                    return Err(OpError::failed(
                        "request_failed",
                        "the request failed; it has no body",
                    ))
                }
                None if Instant::now() >= deadline => {
                    return Err(OpError::failed(
                        "timeout",
                        "the response did not finish loading in time",
                    ))
                }
                None => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        let reply = self
            .call("Network.getResponseBody", json!({"requestId": id}))
            .await
            .map_err(|e| OpError::failed("no_body", bounded(&format!("{e:#}"), 200)))?;
        let body = reply["body"].as_str().unwrap_or_default();
        let base64 = reply["base64Encoded"] == true;
        let (text, binary) = if base64 {
            use base64::Engine;
            match base64::engine::general_purpose::STANDARD
                .decode(body)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
            {
                Some(text) => (text, false),
                None => (body.to_owned(), true),
            }
        } else {
            (body.to_owned(), false)
        };
        if text.len() > BODY_LIMIT {
            return Err(OpError::failed(
                "too_large",
                format!("the body is larger than {} MB", BODY_LIMIT / 1024 / 1024),
            ));
        }
        Ok(json!({"body": text, "base64": binary}))
    }

    // ---- routes ----

    pub(crate) async fn route(&self, pattern: &Value, action: &Value) -> OpResult<Value> {
        let parsed = UrlPattern::parse(pattern)?;
        let kind = action["action"].as_str().unwrap_or("continue");
        if !matches!(kind, "abort" | "fulfill" | "continue") {
            return Err(OpError::not_sent(
                "invalid_argument",
                "route action is abort, fulfill or continue",
            ));
        }
        if kind == "fulfill"
            && action["body"]
                .as_str()
                .is_some_and(|b| b.len() > BODY_LIMIT)
        {
            return Err(OpError::not_sent(
                "invalid_argument",
                "the fulfilled body is too large",
            ));
        }
        if !self.extras.fetch_on.swap(true, Ordering::SeqCst) {
            self.call(
                "Fetch.enable",
                json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}),
            )
            .await
            .map_err(|e| {
                self.extras.fetch_on.store(false, Ordering::SeqCst);
                OpError::not_sent("cdp_error", bounded(&format!("{e:#}"), 200))
            })?;
        }
        let key = key_of(pattern);
        let mut routes = self.extras.routes.lock().unwrap();
        routes.retain(|r| r.key != key);
        routes.push(Route {
            pattern: parsed,
            key,
            action: action.clone(),
        });
        Ok(json!({"routes": routes.len()}))
    }

    pub(crate) async fn unroute(&self, pattern: Option<&Value>) -> OpResult<Value> {
        let left = {
            let mut routes = self.extras.routes.lock().unwrap();
            match pattern {
                Some(p) => {
                    let key = key_of(p);
                    routes.retain(|r| r.key != key);
                }
                None => routes.clear(),
            }
            routes.len()
        };
        if left == 0 && self.extras.fetch_on.swap(false, Ordering::SeqCst) {
            let _ = self.call("Fetch.disable", json!({})).await;
        }
        Ok(json!({"routes": left}))
    }

    // ---- cookies ----

    pub(crate) async fn cookies(&self, urls: &Value) -> OpResult<Value> {
        let mut params = json!({});
        if urls.is_array() {
            params["urls"] = urls.clone();
        }
        let reply = self
            .call("Network.getCookies", params)
            .await
            .map_err(cdp_failed)?;
        Ok(reply["cookies"].clone())
    }

    pub(crate) async fn set_cookies(&self, cookies: &Value) -> OpResult<Value> {
        let list = cookies
            .as_array()
            .filter(|l| !l.is_empty() && l.len() <= 100)
            .ok_or_else(|| {
                OpError::not_sent("invalid_argument", "setCookies takes 1-100 cookies")
            })?;
        for cookie in list {
            if cookie["name"].as_str().is_none()
                || cookie["value"].as_str().is_none()
                || (cookie["url"].is_null() && cookie["domain"].is_null())
            {
                return Err(OpError::not_sent(
                    "invalid_argument",
                    "each cookie needs name, value and url or domain",
                ));
            }
        }
        self.call("Network.setCookies", json!({"cookies": list}))
            .await
            .map_err(|e| {
                OpError::OutcomeUnknown(format!(
                    "setting cookies was not confirmed: {}",
                    bounded(&format!("{e:#}"), 200)
                ))
            })?;
        Ok(json!({"set": list.len()}))
    }

    pub(crate) async fn clear_cookies(&self, filter: &Value) -> OpResult<Value> {
        let current = self.cookies(&Value::Null).await?;
        let mut removed = 0;
        for cookie in current.as_array().into_iter().flatten() {
            let wanted = ["name", "domain", "path"]
                .iter()
                .all(|k| filter[*k].is_null() || filter[*k] == cookie[*k]);
            if !wanted {
                continue;
            }
            self.call(
                "Network.deleteCookies",
                json!({"name": cookie["name"], "domain": cookie["domain"], "path": cookie["path"]}),
            )
            .await
            .map_err(|e| {
                OpError::OutcomeUnknown(format!(
                    "clearing cookies was not confirmed: {}",
                    bounded(&format!("{e:#}"), 200)
                ))
            })?;
            removed += 1;
        }
        Ok(json!({"removed": removed}))
    }

    // ---- dialogs and popups ----

    pub(crate) fn set_dialog_policy(&self, args: &Value) -> OpResult<Value> {
        let choice = |key: &str| -> OpResult<Option<bool>> {
            match args[key].as_str() {
                None => Ok(None),
                Some("accept") => Ok(Some(true)),
                Some("dismiss") => Ok(Some(false)),
                Some(_) => Err(OpError::not_sent(
                    "invalid_argument",
                    format!("{key} is accept or dismiss"),
                )),
            }
        };
        let confirm = choice("confirm")?;
        let prompt = choice("prompt")?;
        let beforeunload = choice("beforeunload")?;
        let mut policy = self.extras.dialog_policy.lock().unwrap();
        if let Some(c) = confirm {
            policy.confirm = c;
        }
        match (prompt, args["promptText"].as_str()) {
            (Some(true), text) => {
                policy.prompt = Some(text.unwrap_or_default().chars().take(10_000).collect())
            }
            (Some(false), _) => policy.prompt = None,
            (None, Some(text)) => policy.prompt = Some(text.chars().take(10_000).collect()),
            (None, None) => {}
        }
        if let Some(b) = beforeunload {
            policy.beforeunload = b;
        }
        Ok(
            json!({"confirm": if policy.confirm { "accept" } else { "dismiss" }, "prompt": if policy.prompt.is_some() { "accept" } else { "dismiss" }, "beforeunload": if policy.beforeunload { "accept" } else { "dismiss" }}),
        )
    }

    pub(crate) fn dialog_log(&self) -> Value {
        Value::Array(
            self.extras
                .dialogs
                .lock()
                .unwrap()
                .iter()
                .cloned()
                .collect(),
        )
    }

    /// The next tab or window this page opened that no call has taken yet.
    pub(crate) async fn next_popup(&self, timeout: Duration) -> OpResult<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let taken = self.extras.popups_taken.load(Ordering::SeqCst);
            if let Some(id) = self.extras.popups.lock().unwrap().get(taken).cloned() {
                self.extras.popups_taken.store(taken + 1, Ordering::SeqCst);
                return Ok(id);
            }
            if Instant::now() >= deadline {
                return Err(OpError::failed(
                    "timeout",
                    format!(
                        "the page opened no new tab or window within {} ms",
                        timeout.as_millis()
                    ),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // ---- downloads and PDF ----

    pub(crate) async fn wait_download(&self, since: u64, timeout: Duration) -> OpResult<Value> {
        if self.extras.download_dir.lock().unwrap().is_none() {
            return Err(OpError::not_sent("downloads_off", "downloads are refused in this browser; the host allows them with a download folder (browser-use: --download-dir)"));
        }
        let deadline = Instant::now() + timeout;
        loop {
            let found = self
                .extras
                .downloads
                .lock()
                .unwrap()
                .iter()
                .find(|d| d["seq"].as_u64().unwrap_or(0) > since)
                .cloned();
            if let Some(d) = &found {
                match d["state"].as_str() {
                    Some("completed") if d.get("path").is_some() => {
                        return Ok(
                            json!({"path": d["path"], "suggestedFilename": d["suggestedFilename"], "bytes": d["bytes"], "url": self.show_url(d["url"].as_str().unwrap_or_default())}),
                        );
                    }
                    Some("canceled") => {
                        return Err(OpError::failed(
                            "download_canceled",
                            "the download was canceled",
                        ))
                    }
                    _ => {}
                }
            }
            if Instant::now() >= deadline {
                let what = if found.is_some() {
                    "the download did not finish"
                } else {
                    "no download started"
                };
                return Err(OpError::failed("timeout", format!("{what} within {} ms; start the wait before the click: const d = page.waitForDownload(); await …click(); await d", timeout.as_millis())));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub(crate) async fn pdf(
        &self,
        dir: &std::path::Path,
        name: &str,
        timeout: Duration,
    ) -> OpResult<Value> {
        use base64::Engine;
        let call = self.call(
            "Page.printToPDF",
            json!({"printBackground": true, "preferCSSPageSize": true, "transferMode": "ReturnAsBase64"}),
        );
        let reply = tokio::time::timeout(timeout.max(Duration::from_secs(5)), call)
            .await
            .map_err(|_| OpError::failed("timeout", "Chrome did not render the PDF in time"))?
            .map_err(|e| OpError::failed("pdf_failed", bounded(&format!("{e:#}"), 200)))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(reply["data"].as_str().unwrap_or_default())
            .map_err(|_| OpError::failed("pdf_failed", "Chrome returned no PDF"))?;
        std::fs::create_dir_all(dir).map_err(|e| OpError::failed("io_error", e.to_string()))?;
        let path = dir.join(name);
        std::fs::write(&path, &bytes).map_err(|e| OpError::failed("io_error", e.to_string()))?;
        Ok(json!({"path": path, "bytes": bytes.len()}))
    }

    // ---- frames ----

    /// Resolves a chain of iframe locators to the innermost frame and makes
    /// it the scope of the next operation. Cross-origin frames that run in
    /// another process are reported as such.
    pub(crate) async fn enter_frames(
        &self,
        chain: &[(Spec, Option<i64>)],
        timeout: Duration,
    ) -> OpResult<()> {
        *self.extras.scope.lock().unwrap() = None;
        let deadline = Instant::now() + timeout;
        for (spec, nth) in chain {
            let world = self.world().await?;
            let element = self.unique(&world, spec, *nth, deadline).await?;
            self.enter_frame_element(&element, &format!("{spec:?}")).await?;
        }
        Ok(())
    }

    /// Makes the frame shown by the `<iframe>` element `element` (an object
    /// of the current scope) the scope. A frame of another site runs in its
    /// own process; it is reached through its own session, never by loading
    /// its address in the page.
    pub(crate) async fn enter_frame_element(&self, element: &str, label: &str) -> OpResult<()> {
        self.scope_frame(element, label, true).await
    }

    pub(super) async fn scope_frame(
        &self,
        element: &str,
        label: &str,
        scroll: bool,
    ) -> OpResult<()> {
        let node = self
            .call("DOM.describeNode", json!({"objectId": element}))
            .await
            .map_err(cdp_failed)?;
        let tag = node["node"]["nodeName"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if tag != "iframe" && tag != "frame" {
            return Err(OpError::failed(
                "not_a_frame",
                format!("{label} is not an <iframe>"),
            ));
        }
        let Some(frame_id) = node["node"]["frameId"].as_str().map(str::to_owned) else {
            return Err(OpError::failed(
                "not_a_frame",
                format!("{label} has no loaded frame yet"),
            ));
        };
        if scroll {
            let _ = self
                .call("DOM.scrollIntoViewIfNeeded", json!({"objectId": element}))
                .await;
        }
        let world = self.world().await?;
        let blocked = self
            .helper(&world, Some(element), "blockedBy", &[], true)
            .await
            .ok()
            .and_then(|v| v["value"].as_str().map(str::to_owned))
            .or_else(|| self.scoped_frame().and_then(|s| s.blocked));
        // A frame that is not shown has no box; its document can still be read.
        let quads = match self.call("DOM.getBoxModel", json!({"objectId": element})).await {
            Err(_) if scroll => Value::Null,
            quads => quads.map_err(cdp_failed)?,
        };
        let content = &quads["model"]["content"];
        let current = self.scoped_frame();
        let (session, base) = current
            .as_ref()
            .map(|s| (s.session.clone(), s.base))
            .unwrap_or((None, (0.0, 0.0)));
        let offset = (
            base.0 + content[0].as_f64().unwrap_or(0.0),
            base.1 + content[1].as_f64().unwrap_or(0.0),
        );
        let probe = self
            .call(
                "Page.createIsolatedWorld",
                json!({"frameId": frame_id, "worldName": "dcl-native", "grantUniveralAccess": false}),
            )
            .await;
        if probe.is_ok() {
            *self.extras.scope.lock().unwrap() = Some(Scope {
                frame_id,
                offset,
                session,
                base,
                blocked,
                owner: element.to_owned(),
                parent: current.map(Arc::new),
            });
            return Ok(());
        }
        // Another process: its target id is the frame id.
        let unreachable = |why: String| {
            OpError::failed(
                "cross_origin_frame",
                format!("{label} shows a page from another site that could not be reached ({why})"),
            )
        };
        let flat = self.flat().await.map_err(|e| unreachable(format!("{e:#}")))?;
        let own = flat
            .session(&frame_id)
            .await
            .map_err(|e| unreachable(bounded(&format!("{e:#}"), 160)))?;
        flat.call(
            Some(&own),
            "Page.createIsolatedWorld",
            json!({"frameId": frame_id, "worldName": "dcl-native", "grantUniveralAccess": false}),
        )
        .await
        .map_err(|e| unreachable(bounded(&format!("{e:#}"), 160)))?;
        *self.extras.scope.lock().unwrap() = Some(Scope {
            frame_id,
            offset,
            session: Some(own),
            base: offset,
            blocked,
            owner: element.to_owned(),
            parent: current.map(Arc::new),
        });
        Ok(())
    }

    /// Measures again where the scope's frames are. Scrolling to something in
    /// a frame also scrolls the pages around it. False when a frame has no
    /// box or went away.
    pub(super) async fn relocate_scope(&self) -> bool {
        let Some(innermost) = self.scoped_frame() else {
            return true;
        };
        let restore = crate::page::RestoreScope(self, Some(innermost.clone()));
        let mut path = vec![innermost.clone()];
        while let Some(parent) = path[path.len() - 1].parent.clone() {
            path.push((*parent).clone());
        }
        let mut outer: Option<Scope> = None;
        for mut scope in path.into_iter().rev() {
            *self.extras.scope.lock().unwrap() = outer.clone();
            let Ok(quads) = self
                .call("DOM.getBoxModel", json!({"objectId": scope.owner}))
                .await
            else {
                return false;
            };
            let content = &quads["model"]["content"];
            let (Some(x), Some(y)) = (content[0].as_f64(), content[1].as_f64()) else {
                return false;
            };
            let (session, base) = outer
                .as_ref()
                .map(|s| (s.session.clone(), s.base))
                .unwrap_or((None, (0.0, 0.0)));
            scope.offset = (base.0 + x, base.1 + y);
            scope.base = if scope.session == session { base } else { scope.offset };
            scope.parent = outer.map(Arc::new);
            outer = Some(scope);
        }
        drop(restore);
        *self.extras.scope.lock().unwrap() = outer;
        true
    }

    /// What lies over the scope's frames at a point of the top page, if
    /// anything: a header, a loading layer, or the page's edge while it is
    /// still scrolling.
    pub(super) async fn over_frames(&self, x: f64, y: f64) -> OpResult<Option<String>> {
        let mut scope = self.scoped_frame();
        let _restore = crate::page::RestoreScope(self, scope.clone());
        while let Some(inner) = scope {
            let outer = inner.parent.as_deref().cloned();
            let (ox, oy) = outer.as_ref().map(|s| s.offset).unwrap_or((0.0, 0.0));
            *self.extras.scope.lock().unwrap() = outer.clone();
            let world = self.world().await?;
            let hit = self
                .helper(&world, Some(&inner.owner), "hits", &[json!(x - ox), json!(y - oy)], true)
                .await?["value"]
                .clone();
            if hit["ok"] != true {
                return Ok(Some(hit["covering"].as_str().unwrap_or("").to_owned()));
            }
            scope = outer;
        }
        Ok(None)
    }

    /// Every frame of the page, nested ones and frames of other sites
    /// included (at most 40, 6 deep): where it is and how to act in it.
    pub(crate) async fn frames(&self, timeout: Duration) -> OpResult<Value> {
        let deadline = Instant::now() + timeout;
        let result = self.list_frames(deadline).await;
        self.leave_frames();
        result
    }

    async fn list_frames(&self, deadline: Instant) -> OpResult<Value> {
        let set = |scope: Option<Scope>| *self.extras.scope.lock().unwrap() = scope;
        set(None);
        let world = self.world().await?;
        let info = self.helper(&world, None, "frameInfo", &[], true).await?["value"].clone();
        let mut out = vec![json!({
            "index": 0,
            "parent": null,
            "url": self.show_url(info["url"].as_str().unwrap_or_default()),
            "title": info["title"],
            "process": "page",
            "path": [],
        })];
        let mut queue: VecDeque<(usize, Vec<Value>, Option<Scope>, usize)> =
            VecDeque::from([(0, Vec::new(), None, 0)]);
        while let Some((parent, path, scope, depth)) = queue.pop_front() {
            if depth >= 6 || out.len() >= 40 || Instant::now() > deadline {
                continue;
            }
            set(scope.clone());
            let Ok(world) = self.world().await else {
                continue;
            };
            let hops = self.helper(&world, None, "frameHops", &[], true).await?["value"].clone();
            for hop in hops.as_array().cloned().unwrap_or_default() {
                if out.len() >= 40 {
                    break;
                }
                set(scope.clone());
                let link = json!({"by": hop["by"], "nth": hop["nth"]});
                let mut entry = json!({
                    "index": out.len(),
                    "parent": parent,
                    "name": hop["name"],
                    "title": hop["title"],
                });
                if hop["visible"] == false {
                    entry["hidden"] = json!(true);
                }
                let mut child_path = path.clone();
                child_path.push(link.clone());
                entry["path"] = json!(child_path);
                let entered = async {
                    let spec = Spec::parse(&link)?;
                    let world = self.world().await?;
                    let element = self
                        .unique(&world, &spec, link["nth"].as_i64(), Instant::now())
                        .await?;
                    self.enter_frame_element(&element, "the frame").await
                }
                .await;
                match entered {
                    Ok(()) => {
                        let inner = self.scoped_frame();
                        let own = inner.as_ref().and_then(|s| s.session.clone());
                        let theirs = scope.as_ref().and_then(|s| s.session.clone());
                        entry["process"] = json!(if own.is_some() && own != theirs { "own" } else { "page" });
                        if let Ok(world) = self.world().await {
                            if let Ok(info) = self.helper(&world, None, "frameInfo", &[], true).await {
                                let info = &info["value"];
                                entry["url"] = json!(self.show_url(info["url"].as_str().unwrap_or_default()));
                                if entry["title"].as_str().unwrap_or_default().is_empty() {
                                    entry["title"] = info["title"].clone();
                                }
                                if entry["name"].as_str().unwrap_or_default().is_empty() {
                                    entry["name"] = info["name"].clone();
                                }
                            }
                        }
                        queue.push_back((out.len(), child_path, inner, depth + 1));
                    }
                    Err(error) => {
                        entry["unreachable"] = json!(error.reason());
                    }
                }
                out.push(entry);
            }
        }
        Ok(Value::Array(out))
    }

    /// Milliseconds spent waiting for elements so far.
    pub(crate) fn locator_wait_ms(&self) -> u64 {
        self.extras.locator_wait_ms.load(Ordering::Relaxed)
    }

    /// How many downloads the page has started so far.
    pub(crate) fn download_count(&self) -> usize {
        self.extras.downloads.lock().unwrap().len()
    }

    pub(crate) fn leave_frames(&self) {
        *self.extras.scope.lock().unwrap() = None;
    }

    // ---- drag and drop ----

    pub(crate) async fn drag_to(
        &self,
        source: &Spec,
        source_nth: Option<i64>,
        target: &Spec,
        target_nth: Option<i64>,
        timeout: Duration,
    ) -> OpResult<Value> {
        use chromiumoxide::cdp::browser_protocol::input::EventDragIntercepted;
        let (_, _, x1, y1) = self.ready_point(source, source_nth, timeout, false).await?;
        let (_, _, x2, y2) = self.ready_point(target, target_nth, timeout, false).await?;
        let mut intercepted = self
            .page
            .event_listener::<EventDragIntercepted>()
            .await
            .map_err(|e| OpError::not_sent("cdp_error", bounded(&format!("{e:#}"), 200)))?;
        let unknown = |e: anyhow::Error| {
            OpError::OutcomeUnknown(format!(
                "the drag was sent but not confirmed: {}",
                bounded(&format!("{e:#}"), 200)
            ))
        };
        self.call("Input.setInterceptDrags", json!({"enabled": true}))
            .await
            .map_err(unknown)?;
        let mouse = |kind: &str, x: f64, y: f64, buttons: u32| json!({"type": kind, "x": x, "y": y, "button": "left", "buttons": buttons, "clickCount": 1});
        let result = async {
            self.call("Input.dispatchMouseEvent", mouse("mouseMoved", x1, y1, 0))
                .await?;
            self.call("Input.dispatchMouseEvent", mouse("mousePressed", x1, y1, 1))
                .await?;
            let mut data = None;
            for step in 1..=10 {
                let t = step as f64 / 10.0;
                let (x, y) = (x1 + (x2 - x1) * t, y1 + (y2 - y1) * t);
                self.call("Input.dispatchMouseEvent", mouse("mouseMoved", x, y, 1))
                    .await?;
                if data.is_none() {
                    if let Ok(Some(event)) =
                        tokio::time::timeout(Duration::from_millis(30), intercepted.next()).await
                    {
                        data = serde_json::to_value(&event.data).ok();
                    }
                }
            }
            let html5 = data.is_some();
            if let Some(data) = data {
                for kind in ["dragEnter", "dragOver", "drop"] {
                    self.call(
                        "Input.dispatchDragEvent",
                        json!({"type": kind, "x": x2, "y": y2, "data": data}),
                    )
                    .await?;
                }
            }
            self.call(
                "Input.dispatchMouseEvent",
                mouse("mouseReleased", x2, y2, 0),
            )
            .await?;
            anyhow::Ok(html5)
        }
        .await;
        let _ = self
            .call("Input.setInterceptDrags", json!({"enabled": false}))
            .await;
        let html5 = result.map_err(unknown)?;
        Ok(json!({"html5": html5}))
    }

    // ---- frames in the world lookup ----

    pub(crate) fn scoped_frame(&self) -> Option<Scope> {
        self.extras.scope.lock().unwrap().clone()
    }
}

/// The Fetch reply for a paused request under the matching route, if any.
fn route_reply(id: &Value, action: Option<&Value>) -> (&'static str, Value) {
    use base64::Engine;
    let Some(action) = action else {
        return ("Fetch.continueRequest", json!({"requestId": id}));
    };
    match action["action"].as_str() {
        Some("abort") => (
            "Fetch.failRequest",
            json!({"requestId": id, "errorReason": "BlockedByClient"}),
        ),
        Some("fulfill") => {
            let mut headers: Vec<Value> = action["headers"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| v.as_str().map(|v| json!({"name": k, "value": v})))
                .collect();
            if let Some(content_type) = action["contentType"].as_str() {
                headers.push(json!({"name": "Content-Type", "value": content_type}));
            }
            let body = action["body"].as_str().unwrap_or_default();
            (
                "Fetch.fulfillRequest",
                json!({
                    "requestId": id,
                    "responseCode": action["status"].as_u64().unwrap_or(200),
                    "responseHeaders": headers,
                    "body": base64::engine::general_purpose::STANDARD.encode(body),
                }),
            )
        }
        _ => {
            let mut params = json!({"requestId": id});
            if let Some(map) = action["headers"].as_object() {
                params["headers"] = Value::Array(
                    map.iter()
                        .filter_map(|(k, v)| v.as_str().map(|v| json!({"name": k, "value": v})))
                        .collect(),
                );
            }
            ("Fetch.continueRequest", params)
        }
    }
}

/// Key combinations: "Control+A", "Shift+Tab", "Meta+Shift+K",
/// "ControlOrMeta+C".
pub(crate) struct Combo {
    pub(crate) mods: Vec<(&'static str, &'static str, u32, u32)>,
    pub(crate) bits: u32,
    pub(crate) name: String,
    pub(crate) code: String,
    pub(crate) vk: u32,
    pub(crate) text: String,
}

pub(crate) fn key_combo(key: &str) -> Option<Combo> {
    let (mods_part, main) = if key.len() > 1 && key.ends_with("++") {
        (&key[..key.len() - 2], "+")
    } else {
        match key.rfind('+') {
            Some(i) if i > 0 && i + 1 < key.len() => (&key[..i], &key[i + 1..]),
            _ => ("", key),
        }
    };
    let mut bits = 0;
    let mut mods = Vec::new();
    if !mods_part.is_empty() {
        for m in mods_part.split('+') {
            let control = ("Control", "ControlLeft", 17, 2);
            let meta = ("Meta", "MetaLeft", 91, 4);
            let found = match m {
                "Shift" => ("Shift", "ShiftLeft", 16, 8),
                "Control" | "Ctrl" => control,
                "Alt" | "Option" => ("Alt", "AltLeft", 18, 1),
                "Meta" | "Command" | "Cmd" => meta,
                "ControlOrMeta" if cfg!(target_os = "macos") => meta,
                "ControlOrMeta" => control,
                _ => return None,
            };
            if bits & found.3 != 0 {
                return None;
            }
            bits |= found.3;
            mods.push(found);
        }
    }
    let (name, code, vk, text) = super::key_spec(main)?;
    let shifted = bits & 8 != 0;
    let text = if bits & (1 | 2 | 4) != 0 {
        String::new()
    } else if shifted {
        text.to_uppercase()
    } else {
        text
    };
    let name = if shifted && name.chars().count() == 1 {
        name.to_uppercase()
    } else {
        name
    };
    Some(Combo {
        mods,
        bits,
        name,
        code,
        vk,
        text,
    })
}

impl Driver {
    /// Presses a key or key combination on whatever has the focus.
    pub(crate) async fn send_combo(&self, combo: &Combo) -> anyhow::Result<()> {
        let mut down = 0;
        for (name, code, vk, bit) in &combo.mods {
            down |= bit;
            self.call(
                "Input.dispatchKeyEvent",
                json!({"type": "rawKeyDown", "key": name, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk, "modifiers": down}),
            )
            .await?;
        }
        let kind = if combo.text.is_empty() {
            "rawKeyDown"
        } else {
            "keyDown"
        };
        for kind in [kind, "keyUp"] {
            let mut event = json!({"type": kind, "key": combo.name, "code": combo.code, "windowsVirtualKeyCode": combo.vk, "nativeVirtualKeyCode": combo.vk, "modifiers": combo.bits});
            if kind == "keyDown" {
                event["text"] = json!(combo.text);
                event["unmodifiedText"] = json!(combo.text);
            }
            if kind == "rawKeyDown" && cfg!(target_os = "macos") && combo.bits == 4 {
                let command = match combo.code.as_str() {
                    "KeyA" => Some("selectAll"),
                    "KeyC" => Some("copy"),
                    "KeyX" => Some("cut"),
                    "KeyV" => Some("paste"),
                    "KeyZ" => Some("undo"),
                    _ => None,
                };
                if let Some(command) = command {
                    event["commands"] = json!([command]);
                }
            }
            self.call("Input.dispatchKeyEvent", event).await?;
        }
        for (name, code, vk, bit) in combo.mods.iter().rev() {
            down &= !bit;
            self.call(
                "Input.dispatchKeyEvent",
                json!({"type": "keyUp", "key": name, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk, "modifiers": down}),
            )
            .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos_parse_modifiers_and_the_key() {
        let c = key_combo("Control+a").unwrap();
        assert_eq!((c.bits, c.code.as_str(), c.text.as_str()), (2, "KeyA", ""));
        let c = key_combo("Shift+Tab").unwrap();
        assert_eq!((c.bits, c.name.as_str()), (8, "Tab"));
        let c = key_combo("Shift+a").unwrap();
        assert_eq!((c.name.as_str(), c.text.as_str()), ("A", "A"));
        let c = key_combo("Control++").unwrap();
        assert_eq!((c.bits, c.name.as_str()), (2, "+"));
        assert_eq!(key_combo("+").unwrap().name, "+");
        assert!(key_combo("Control+Control+a").is_none());
        assert!(key_combo("Hyper+a").is_none());
        assert_eq!(key_combo("Enter").unwrap().bits, 0);
    }

    #[test]
    fn url_patterns_match_like_playwright() {
        let glob = UrlPattern::parse(&json!("**/api/*")).unwrap();
        assert!(glob.matches("https://a.test/v1/api/items"));
        assert!(!glob.matches("https://a.test/v1/api/items/2"));
        let exact = UrlPattern::parse(&json!("https://a.test/x")).unwrap();
        assert!(exact.matches("https://a.test/x") && !exact.matches("https://a.test/x?y"));
        let re = UrlPattern::parse(&json!({"regex": {"source": "ITEMS", "flags": "i"}})).unwrap();
        assert!(re.matches("https://a.test/items"));
        assert!(UrlPattern::parse(&json!({"regex": {"source": "a", "flags": "q"}})).is_err());
    }
}
