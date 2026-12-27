//! Page operations of the first native contract.
//!
//! Each operation re-resolves its target, waits only for observations (never
//! repeats input), and reports whether anything that may change the page was
//! already sent when it fails.

use crate::cdp::Driver;
use base64::Engine as _;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const HELPERS: &str = include_str!("helpers.js");
const POLL: Duration = Duration::from_millis(100);

/// dsb's default action timeout.
pub const ACTION_TIMEOUT: Duration = Duration::from_millis(6500);
/// A page call with no time limit of its own counts as unknown after this.
pub const PAGE_CALL_LIMIT: Duration = Duration::from_secs(90);
/// Default navigation timeout.
pub const NAVIGATION_TIMEOUT: Duration = Duration::from_secs(30);

/// Why an operation failed, and whether its outcome is known.
#[derive(Debug, thiserror::Error)]
pub enum OpError {
    /// Nothing was sent to the page.
    #[error("{message}")]
    NotSent {
        reason: &'static str,
        message: String,
    },
    /// Something was sent and the page answered, but the operation did not succeed.
    #[error("{message}")]
    Failed {
        reason: &'static str,
        message: String,
    },
    /// Something that may change the page was sent and its result is not known.
    #[error("{0}")]
    OutcomeUnknown(String),
}

impl OpError {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::NotSent { reason, .. } | Self::Failed { reason, .. } => reason,
            Self::OutcomeUnknown(_) => "outcome_unknown",
        }
    }

    fn not_sent(reason: &'static str, message: impl Into<String>) -> Self {
        Self::NotSent {
            reason,
            message: message.into(),
        }
    }

    fn failed(reason: &'static str, message: impl Into<String>) -> Self {
        Self::Failed {
            reason,
            message: message.into(),
        }
    }
}

type OpResult<T> = Result<T, OpError>;

/// A remote object handle with its isolated world.
struct World {
    helpers: String,
}

fn cdp_failed(error: anyhow::Error) -> OpError {
    let text = format!("{error:#}");
    if text.contains("Cannot find context")
        || text.contains("Execution context was destroyed")
        || text.contains("Inspected target navigated")
    {
        OpError::failed(
            "page_changed",
            "the page closed or navigated during the call",
        )
    } else if text.contains("Could not find node") || text.contains("No node with given id") {
        OpError::failed("page_changed", "the element was replaced during the call")
    } else {
        OpError::failed("cdp_error", bounded(&text, 300))
    }
}

pub(crate) fn bounded(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

impl Driver {
    async fn world(&self) -> OpResult<World> {
        let tree = self
            .call("Page.getFrameTree", json!({}))
            .await
            .map_err(cdp_failed)?;
        let frame = tree["frameTree"]["frame"]["id"]
            .as_str()
            .ok_or_else(|| OpError::failed("cdp_error", "no main frame"))?;
        let created = self
            .call(
                "Page.createIsolatedWorld",
                json!({"frameId": frame, "worldName": "dcl-native", "grantUniveralAccess": false}),
            )
            .await
            .map_err(cdp_failed)?;
        let context = created["executionContextId"]
            .as_i64()
            .ok_or_else(|| OpError::failed("cdp_error", "no isolated world"))?;
        let helpers = self
            .call(
                "Runtime.evaluate",
                json!({"expression": HELPERS, "contextId": context}),
            )
            .await
            .map_err(cdp_failed)?;
        let id = helpers["result"]["objectId"]
            .as_str()
            .ok_or_else(|| OpError::failed("cdp_error", "helpers unavailable"))?;
        Ok(World {
            helpers: id.to_owned(),
        })
    }

    /// Calls a helper method. With `on`, `this` is that element.
    async fn helper(
        &self,
        world: &World,
        on: Option<&str>,
        name: &str,
        args: &[Value],
        by_value: bool,
    ) -> OpResult<Value> {
        let mut arguments = vec![json!({"objectId": world.helpers})];
        arguments.extend(args.iter().map(|value| json!({"value": value})));
        let reply = self
            .call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": on.unwrap_or(&world.helpers),
                    "functionDeclaration": format!("function(h, ...a) {{ return h.{name}.apply(this, a); }}"),
                    "arguments": arguments,
                    "returnByValue": by_value,
                    "awaitPromise": true,
                }),
            )
            .await
            .map_err(cdp_failed)?;
        if let Some(details) = reply.get("exceptionDetails") {
            let text = details["exception"]["description"]
                .as_str()
                .or(details["text"].as_str())
                .unwrap_or("error");
            let reason = if text.contains("is not a valid selector") {
                "invalid_selector"
            } else {
                "page_error"
            };
            return Err(OpError::failed(
                reason,
                bounded(text.lines().next().unwrap_or(text), 300),
            ));
        }
        Ok(reply["result"].clone())
    }

    /// The single element matching `selector`, waiting while there is none.
    async fn unique(&self, world: &World, selector: &str, deadline: Instant) -> OpResult<String> {
        loop {
            let found = self
                .helper(world, None, "resolve", &[json!(selector)], false)
                .await?;
            if let Some(id) = found["objectId"].as_str() {
                return Ok(id.to_owned());
            }
            let count = found["value"].as_u64().unwrap_or(0);
            if count > 1 {
                return Err(OpError::failed("several_matches", format!("the locator {selector:?} matches {count} elements; use a more precise selector")));
            }
            if Instant::now() >= deadline {
                return Err(OpError::failed(
                    "not_found",
                    format!("no element matches {selector:?}; the page may already have moved on"),
                ));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Waits until a unique element is visible, enabled (and editable) and
    /// actually receives a pointer at its center. Nothing is sent to the page
    /// except reads and scrolling.
    async fn ready_point(
        &self,
        selector: &str,
        timeout: Duration,
        editable: bool,
    ) -> OpResult<(World, String, f64, f64)> {
        let deadline = Instant::now() + timeout;
        let mut last;
        let mut detail = String::new();
        loop {
            let attempt = async {
                let world = self.world().await?;
                let element = self.unique(&world, selector, Instant::now()).await?;
                let state = self
                    .helper(&world, Some(&element), "inspect", &[], true)
                    .await?["value"]
                    .clone();
                if state["connected"] != true || state["visible"] != true {
                    return Ok(Err(("not_visible", String::new())));
                }
                if state["enabled"] != true {
                    return Ok(Err(("disabled", String::new())));
                }
                if editable && state["editable"] != true {
                    return Ok(Err(("not_editable", String::new())));
                }
                if !editable {
                    let _ = self
                        .call("DOM.scrollIntoViewIfNeeded", json!({"objectId": element}))
                        .await;
                }
                let quads = self
                    .call("DOM.getContentQuads", json!({"objectId": element}))
                    .await
                    .map_err(cdp_failed)?;
                let Some(quad) = quads["quads"]
                    .as_array()
                    .and_then(|q| q.first())
                    .and_then(Value::as_array)
                else {
                    return Ok(Err(("not_visible", String::new())));
                };
                let xs: Vec<f64> = quad.iter().step_by(2).filter_map(Value::as_f64).collect();
                let ys: Vec<f64> = quad
                    .iter()
                    .skip(1)
                    .step_by(2)
                    .filter_map(Value::as_f64)
                    .collect();
                let x = xs.iter().sum::<f64>() / xs.len().max(1) as f64;
                let y = ys.iter().sum::<f64>() / ys.len().max(1) as f64;
                let hit = self
                    .helper(&world, Some(&element), "hits", &[json!(x), json!(y)], true)
                    .await?["value"]
                    .clone();
                if hit["ok"] != true {
                    return Ok(Err((
                        "covered",
                        hit["covering"].as_str().unwrap_or("").to_owned(),
                    )));
                }
                Ok(Ok((world, element, x, y)))
            };
            match attempt.await {
                Ok(Ok(found)) => return Ok(found),
                Ok(Err((reason, what))) => {
                    last = reason;
                    detail = what;
                }
                Err(OpError::Failed {
                    reason: "not_found" | "page_changed",
                    ..
                }) => last = "not_found",
                Err(other) => return Err(other),
            }
            if Instant::now() >= deadline {
                let message = match last {
                    "covered" => format!("another element ({detail}) covers {selector:?}"),
                    "disabled" => format!("{selector:?} stayed disabled"),
                    "not_editable" => format!("{selector:?} is not an editable field"),
                    "not_visible" => format!("{selector:?} stayed hidden"),
                    _ => format!(
                        "no element matches {selector:?}; the page may already have moved on"
                    ),
                };
                return Err(OpError::failed(
                    last,
                    format!(
                        "{message} (waited {} ms; nothing was clicked or typed)",
                        timeout.as_millis()
                    ),
                ));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    pub(crate) async fn click(&self, selector: &str, timeout: Duration) -> OpResult<Value> {
        let (_world, _element, x, y) = self.ready_point(selector, timeout, false).await?;
        // From here on the page may react, so any failure is an unknown outcome.
        let mouse = |kind: &'static str| json!({"type": kind, "x": x, "y": y, "button": "left", "buttons": if kind == "mousePressed" { 1 } else { 0 }, "clickCount": 1});
        for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
            if let Err(error) = self.call("Input.dispatchMouseEvent", mouse(kind)).await {
                return Err(OpError::OutcomeUnknown(format!(
                    "click on {selector:?} was sent but not confirmed: {}",
                    bounded(&format!("{error:#}"), 200)
                )));
            }
        }
        Ok(Value::Null)
    }

    pub(crate) async fn fill(
        &self,
        selector: &str,
        value: &str,
        timeout: Duration,
    ) -> OpResult<Value> {
        let (world, element, _, _) = self.ready_point(selector, timeout, true).await?;
        let unknown = |error: OpError| {
            OpError::OutcomeUnknown(format!(
                "filling {selector:?} was sent but not confirmed: {error}"
            ))
        };
        let focused = self
            .helper(&world, Some(&element), "focusAndSelect", &[], true)
            .await
            .map_err(unknown)?;
        if focused["value"] != true {
            return Err(OpError::failed(
                "not_focused",
                format!("{selector:?} could not take the keyboard focus"),
            ));
        }
        let sent = if value.is_empty() {
            self.key("Delete").await
        } else {
            self.call("Input.insertText", json!({"text": value}))
                .await
                .map(|_| ())
        };
        sent.map_err(|e| {
            OpError::OutcomeUnknown(format!(
                "filling {selector:?} was sent but not confirmed: {}",
                bounded(&format!("{e:#}"), 200)
            ))
        })?;
        let now = self
            .helper(&world, Some(&element), "currentValue", &[], true)
            .await
            .map_err(unknown)?;
        if now["value"].as_str() != Some(value)
            && !(value.is_empty() && now["value"].as_str() == Some(""))
        {
            return Err(OpError::Failed {
                reason: "value_mismatch",
                message: format!("after typing, {selector:?} does not hold the requested value (the page may rewrite input); check it before any retry"),
            });
        }
        Ok(Value::Null)
    }

    async fn key(&self, key: &str) -> anyhow::Result<()> {
        for kind in ["rawKeyDown", "keyUp"] {
            self.call(
                "Input.dispatchKeyEvent",
                json!({"type": kind, "key": key, "code": key, "windowsVirtualKeyCode": 46}),
            )
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn text_content(&self, selector: &str, timeout: Duration) -> OpResult<Value> {
        let world = self.world().await?;
        let element = self
            .unique(&world, selector, Instant::now() + timeout)
            .await?;
        Ok(self
            .helper(&world, Some(&element), "text", &[], true)
            .await?["value"]
            .clone())
    }

    pub(crate) async fn count(&self, selector: &str) -> OpResult<Value> {
        let world = self.world().await?;
        Ok(self
            .helper(&world, None, "count", &[json!(selector)], true)
            .await?["value"]
            .clone())
    }

    pub(crate) async fn wait_for(
        &self,
        selector: &str,
        state: &str,
        timeout: Duration,
    ) -> OpResult<Value> {
        if !matches!(state, "visible" | "hidden" | "attached" | "detached") {
            return Err(OpError::not_sent(
                "invalid_argument",
                "waitFor state must be visible, hidden, attached or detached",
            ));
        }
        let deadline = Instant::now() + timeout;
        loop {
            let attempt = async {
                let world = self.world().await?;
                let found = self
                    .helper(&world, None, "resolve", &[json!(selector)], false)
                    .await?;
                let count = found["value"].as_u64().unwrap_or(1);
                if count > 1 {
                    return Err(OpError::failed(
                        "several_matches",
                        format!("the locator {selector:?} matches {count} elements"),
                    ));
                }
                let visible = match found["objectId"].as_str() {
                    Some(element) => {
                        self.helper(&world, Some(element), "inspect", &[], true)
                            .await?["value"]["visible"]
                            == true
                    }
                    None => false,
                };
                let attached = found["objectId"].is_string();
                Ok(match state {
                    "visible" => visible,
                    "hidden" => !visible,
                    "attached" => attached,
                    _ => !attached,
                })
            };
            match attempt.await {
                Ok(true) => return Ok(Value::Null),
                Ok(false)
                | Err(OpError::Failed {
                    reason: "page_changed",
                    ..
                }) => {}
                Err(other) => return Err(other),
            }
            if Instant::now() >= deadline {
                return Err(OpError::failed(
                    "timeout",
                    format!(
                        "{selector:?} did not become {state} within {} ms",
                        timeout.as_millis()
                    ),
                ));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    pub(crate) async fn goto(&self, url: &str, timeout: Duration) -> OpResult<Value> {
        let parsed = url::Url::parse(url).map_err(|_| {
            OpError::not_sent(
                "invalid_url",
                "goto needs an absolute http(s) URL or about:blank",
            )
        })?;
        let allowed = matches!(parsed.scheme(), "http" | "https") || url == "about:blank";
        if !allowed {
            return Err(OpError::not_sent(
                "invalid_url",
                format!(
                    "native Browser only navigates to http:, https: or about:blank, not {}:",
                    parsed.scheme()
                ),
            ));
        }
        let navigate = self.call("Page.navigate", json!({"url": url}));
        let reply = match tokio::time::timeout(timeout, navigate).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(error)) => {
                return Err(OpError::OutcomeUnknown(format!(
                    "navigation was sent but not confirmed: {}",
                    bounded(&format!("{error:#}"), 200)
                )))
            }
            Err(_) => {
                return Err(OpError::OutcomeUnknown(
                    "navigation was sent but did not answer in time".into(),
                ))
            }
        };
        if let Some(error) = reply["errorText"].as_str().filter(|t| !t.is_empty()) {
            return Err(OpError::failed(
                "navigation_failed",
                format!("navigation failed: {error}"),
            ));
        }
        let deadline = Instant::now() + timeout;
        let loader = reply["loaderId"].as_str().map(str::to_owned);
        // Wait for the new document (not the old one) to finish loading.
        loop {
            let current = match &loader {
                Some(loader) => self
                    .call("Page.getFrameTree", json!({}))
                    .await
                    .ok()
                    .is_some_and(|tree| {
                        tree["frameTree"]["frame"]["loaderId"].as_str() == Some(loader)
                    }),
                None => true,
            };
            let ready = if current {
                self.call(
                    "Runtime.evaluate",
                    json!({"expression": "document.readyState", "returnByValue": true}),
                )
                .await
                .ok()
                .and_then(|r| r["result"]["value"].as_str().map(str::to_owned))
            } else {
                None
            };
            if ready.as_deref() == Some("complete") {
                break;
            }
            if Instant::now() >= deadline {
                return Err(OpError::failed(
                    "timeout",
                    format!(
                        "the page did not finish loading within {} ms",
                        timeout.as_millis()
                    ),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(Value::Null)
    }

    pub(crate) async fn read(&self, expression: &'static str) -> OpResult<Value> {
        let reply = self
            .call(
                "Runtime.evaluate",
                json!({"expression": expression, "returnByValue": true}),
            )
            .await
            .map_err(cdp_failed)?;
        Ok(reply["result"]["value"].clone())
    }

    /// Runs page code in the page's own world with one JSON argument passed
    /// as a CDP value, never spliced into the source.
    pub(crate) async fn evaluate(
        &self,
        function: &str,
        arg: Option<&Value>,
        timeout: Duration,
    ) -> OpResult<Value> {
        let global = self
            .call(
                "Runtime.evaluate",
                json!({"expression": "globalThis", "returnByValue": false}),
            )
            .await
            .map_err(cdp_failed)?;
        let global = global["result"]["objectId"]
            .as_str()
            .ok_or_else(|| OpError::failed("cdp_error", "no page global"))?
            .to_owned();
        let mut params = json!({
            "objectId": global,
            "functionDeclaration": function,
            "returnByValue": true,
            "awaitPromise": true,
        });
        if let Some(arg) = arg {
            params["arguments"] = json!([{"value": arg}]);
        }
        let reply = match tokio::time::timeout(timeout, self.call("Runtime.callFunctionOn", params))
            .await
        {
            Ok(Ok(reply)) => reply,
            Ok(Err(error)) => {
                let text = format!("{error:#}");
                return Err(OpError::OutcomeUnknown(
                    if text.contains("context") || text.contains("navigated") {
                        "page.evaluate was interrupted by a navigation or page change; its effects are unknown".into()
                    } else {
                        format!(
                            "page.evaluate was sent but not confirmed: {}",
                            bounded(&text, 200)
                        )
                    },
                ));
            }
            Err(_) => {
                return Err(OpError::OutcomeUnknown(format!(
                    "page.evaluate did not settle within {} s; its effects are unknown",
                    timeout.as_secs()
                )))
            }
        };
        if let Some(details) = reply.get("exceptionDetails") {
            let text = details["exception"]["description"]
                .as_str()
                .or(details["text"].as_str())
                .unwrap_or("error");
            return Err(OpError::failed(
                "page_exception",
                format!(
                    "page code threw: {}",
                    bounded(text.lines().next().unwrap_or(text), 300)
                ),
            ));
        }
        let result = &reply["result"];
        if result["type"] == "undefined" {
            return Ok(Value::Null);
        }
        if result.get("value").is_none() && result.get("unserializableValue").is_some() {
            return Ok(Value::String(
                result["unserializableValue"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            ));
        }
        Ok(result["value"].clone())
    }

    pub(crate) async fn screenshot(&self, dir: &Path, name: &str) -> OpResult<Value> {
        let shot = self
            .call("Page.captureScreenshot", json!({"format": "png"}))
            .await
            .map_err(cdp_failed)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(shot["data"].as_str().unwrap_or_default())
            .map_err(|_| OpError::failed("cdp_error", "invalid screenshot data"))?;
        let (width, height) = png_size(&bytes)
            .ok_or_else(|| OpError::failed("cdp_error", "screenshot is not a PNG"))?;
        std::fs::create_dir_all(dir).map_err(|e| {
            OpError::failed(
                "io_error",
                format!("cannot create the screenshot folder: {e}"),
            )
        })?;
        let path: PathBuf = dir.join(name);
        std::fs::write(&path, &bytes)
            .map_err(|e| OpError::failed("io_error", format!("cannot save the screenshot: {e}")))?;
        Ok(
            json!({"path": path.display().to_string(), "width": width, "height": height, "bytes": bytes.len()}),
        )
    }

    pub(crate) async fn browser_state(&self, include_elements: bool) -> OpResult<Value> {
        let world = self.world().await?;
        let mut state = self
            .helper(
                &world,
                None,
                "state",
                &[json!(include_elements), json!(120)],
                true,
            )
            .await?["value"]
            .clone();
        if let Some(url) = state["url"].as_str() {
            state["url"] = json!(redact_url(url));
        }
        Ok(state)
    }

    /// The fixed recovery check: the origin of the live page, or `None` when
    /// the page cannot be read.
    pub(crate) async fn origin(&self) -> Option<String> {
        let reply = self
            .call(
                "Runtime.evaluate",
                json!({"expression": "location.origin", "returnByValue": true}),
            )
            .await
            .ok()?;
        reply["result"]["value"].as_str().map(str::to_owned)
    }
}

/// Origin and path only: no user info, query or fragment.
pub fn redact_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => {
            let mut text = format!("{}{}", parsed.origin().ascii_serialization(), parsed.path());
            if parsed.query().is_some() {
                text.push_str("?…");
            }
            text
        }
        Ok(parsed) => format!("{}:", parsed.scheme()),
        Err(_) => String::new(),
    }
}

fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_lose_credentials_queries_and_fragments() {
        assert_eq!(
            redact_url("https://u:p@example.test/a/b?token=1#x"),
            "https://example.test/a/b?…"
        );
        assert_eq!(
            redact_url("http://127.0.0.1:8080/"),
            "http://127.0.0.1:8080/"
        );
        assert_eq!(redact_url("about:blank"), "about:");
        assert_eq!(redact_url("data:text/html,secret"), "data:");
    }
}
