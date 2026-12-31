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

pub(crate) mod extras;
pub(crate) mod observe;
pub(crate) mod snapshot;

const HELPERS: &str = include_str!("helpers.js");

/// What a locator points at: a CSS string or a structured locator (text,
/// role, label, placeholder, test id, alt text, title), optionally inside
/// another locator. Validated by [`Spec::parse`]; `label` is for messages.
#[derive(Clone)]
pub struct Spec {
    pub(crate) value: Value,
    pub(crate) label: String,
}

impl std::fmt::Debug for Spec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.label)
    }
}

const KINDS: &[&str] = &[
    "css",
    "text",
    "role",
    "label",
    "placeholder",
    "testId",
    "altText",
    "title",
    "frameName",
    "frameUrl",
];

impl Spec {
    /// The `@N` snapshot reference this locator is, if it is one.
    pub(crate) fn reference(&self) -> Option<u32> {
        match &self.value {
            Value::String(text) => snapshot::ref_number(text),
            Value::Object(map) if map.get("kind") == Some(&json!("css")) && map.get("parent").map_or(true, Value::is_null) => {
                map.get("value").and_then(Value::as_str).and_then(snapshot::ref_number)
            }
            _ => None,
        }
    }

    pub fn css(selector: &str) -> Self {
        Self {
            value: json!(selector),
            label: selector.to_owned(),
        }
    }

    /// From a script's `selector` (CSS string) or `by` (structured) argument.
    pub fn parse(args: &Value) -> Result<Self, OpError> {
        if let Some(css) = args["selector"].as_str() {
            return Self::checked_css(css);
        }
        Self::structured(&args["by"], 0)
    }

    fn checked_css(css: &str) -> Result<Self, OpError> {
        if css.is_empty() || css.len() > 4096 {
            return Err(OpError::not_sent(
                "invalid_argument",
                "a CSS selector must be 1..4096 characters",
            ));
        }
        Ok(Self::css(css))
    }

    fn structured(by: &Value, depth: usize) -> Result<Self, OpError> {
        let invalid = |m: &str| OpError::not_sent("invalid_argument", m.to_owned());
        let object = by
            .as_object()
            .ok_or_else(|| invalid("a locator needs a selector"))?;
        if depth > 8 {
            return Err(invalid("locators may be nested at most 8 deep"));
        }
        for key in object.keys() {
            if !matches!(key.as_str(), "kind" | "value" | "name" | "exact" | "parent") {
                return Err(invalid(&format!("unknown locator field {key}")));
            }
        }
        let kind = by["kind"].as_str().unwrap_or_default();
        if !KINDS.contains(&kind) {
            return Err(invalid(&format!("unknown locator kind {kind:?}")));
        }
        let text = |v: &Value, what: &str| -> Result<String, OpError> {
            match v {
                Value::String(s) if s.len() <= 4096 => Ok(format!("{s:?}")),
                Value::Object(o) if o.len() == 1 => {
                    let source = v["regex"]["source"].as_str().filter(|s| s.len() <= 4096);
                    let flags = v["regex"]["flags"].as_str().unwrap_or_default();
                    match source {
                        Some(source) if flags.chars().all(|c| "imsu".contains(c)) => {
                            Ok(format!("/{source}/{flags}"))
                        }
                        _ => Err(invalid(&format!("{what} must be a string or a RegExp"))),
                    }
                }
                _ => Err(invalid(&format!("{what} must be a string or a RegExp"))),
            }
        };
        let value = match kind {
            "css" => {
                let css = by["value"]
                    .as_str()
                    .ok_or_else(|| invalid("a CSS locator needs a string"))?;
                Self::checked_css(css)?.label
            }
            "testId" | "role" => {
                let v = by["value"]
                    .as_str()
                    .filter(|v| !v.is_empty() && v.len() <= 200)
                    .ok_or_else(|| invalid(&format!("{kind} needs a string")))?;
                if kind == "role" {
                    v.to_owned()
                } else {
                    format!("{v:?}")
                }
            }
            _ => text(&by["value"], kind)?,
        };
        if !(by["exact"].is_null() || by["exact"].is_boolean()) {
            return Err(invalid("exact must be true or false"));
        }
        let mut label = if kind == "css" {
            value
        } else {
            format!("{kind}={value}")
        };
        if !by["name"].is_null() {
            if kind != "role" {
                return Err(invalid("name applies to getByRole only"));
            }
            label = format!("{label}[name={}]", text(&by["name"], "name")?);
        }
        if !by["parent"].is_null() {
            let link = &by["parent"];
            let parent = Self::structured(&link["spec"], depth + 1)?;
            let nth = match &link["nth"] {
                Value::Null => String::new(),
                Value::Number(n) if n.as_i64().is_some_and(|n| n.unsigned_abs() <= 100_000) => {
                    format!(" >> nth={n}")
                }
                _ => return Err(invalid("nth must be an integer")),
            };
            label = format!("{}{nth} >> {label}", parent.label);
        }
        Ok(Self {
            value: by.clone(),
            label,
        })
    }
}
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
    /// The isolated world's execution context.
    context: i64,
}

// Restore the caller's scope even if a read is cancelled mid-frame.
pub(super) struct RestoreScope<'a>(&'a Driver, Option<extras::Scope>);

impl Drop for RestoreScope<'_> {
    fn drop(&mut self) {
        *self.0.extras.scope.lock().unwrap() = self.1.take();
    }
}

impl crate::ControlledPage {
    /// Foreground terminal only. Not an operation in the script dispatch table.
    /// Hold the exact isolated-world handles across the user's confirmation.
    pub async fn enter_otp<S: std::ops::Deref<Target = String>>(
        &self,
        prompt: impl FnOnce(&str, &str) -> Option<S>,
    ) -> Result<bool, &'static str> {
        const FOCUS: &str = "Focus an empty, single verification-code field on HTTPS, or complete verification in the browser.";
        const CHANGED: &str = "The page or focus changed. No code was sent.";
        const UNSAFE: &str =
            "Cannot verify browser extensions. Complete verification in the browser.";
        if !self
            .untrusted_extensions()
            .await
            .map_err(|_| UNSAFE)?
            .is_empty()
        {
            return Err(UNSAFE);
        }
        let driver = self.driver().map_err(|_| FOCUS)?;
        let _restore = RestoreScope(driver, driver.scoped_frame());
        driver.leave_frames();
        let mut chain = Vec::new();
        loop {
            if chain.len() > 6 || driver.scoped_frame().is_some_and(|s| s.blocked.is_some()) {
                return Err(FOCUS);
            }
            let world = driver.world().await.map_err(|_| FOCUS)?;
            let node = driver
                .helper(&world, None, "otpTarget", &[], false)
                .await
                .map_err(|_| FOCUS)?;
            let el = node["objectId"].as_str().ok_or(FOCUS)?;
            let origin = driver
                .helper(&world, Some(el), "otpOrigin", &[], true)
                .await
                .map_err(|_| FOCUS)?;
            let origin = origin["value"]
                .as_str()
                .filter(|s| s.starts_with("https://"))
                .ok_or(FOCUS)?;
            let info = driver
                .helper(&world, Some(el), "inspect", &[], true)
                .await
                .map_err(|_| FOCUS)?;
            chain.push((
                driver.scoped_frame(),
                world,
                el.to_owned(),
                origin.to_owned(),
            ));
            if info["value"]["tag"] == "input" {
                break;
            }
            driver
                .scope_frame(el, "verification frame", false)
                .await
                .map_err(|_| FOCUS)?;
        }
        let (_, world, el, origin) = chain.last().unwrap();
        let Some(code) = prompt(&chain[0].3, origin) else { return Ok(false) };
        if !(4..=10).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Expected 4–10 digits. No code was sent.");
        }
        driver.leave_frames();
        if !self
            .untrusted_extensions()
            .await
            .map_err(|_| UNSAFE)?
            .is_empty()
        {
            return Err(UNSAFE);
        }
        for (scope, w, element, expected) in &chain {
            *driver.extras.scope.lock().unwrap() = scope.clone();
            let now = driver
                .helper(w, Some(element), "otpOrigin", &[], true)
                .await
                .map_err(|_| CHANGED)?;
            if now["value"].as_str() != Some(expected) {
                return Err(CHANGED);
            }
        }
        match driver.helper(world, Some(el), "enterOtp", &[json!(origin), json!(code.as_str())], true).await {
            Ok(result) if result["value"] == true => Ok(true),
            _ => Err("Cannot confirm insertion. Check the browser before doing anything else; do not replay."),
        }
    }
}

fn cdp_failed(error: anyhow::Error) -> OpError {
    let text = format!("{error:#}");
    if text.contains("Cannot find context")
        || text.contains("Execution context was destroyed")
        || text.contains("Inspected target navigated")
        || text.contains("No frame with given id")
        || text.contains("Frame was detached")
    {
        OpError::failed(
            "page_changed",
            "the page closed or navigated during the call",
        )
    } else if text.contains("Could not find node")
        || text.contains("No node with given id")
        || text.contains("Node is detached")
    {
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
        let scoped = self.scoped_frame().map(|s| s.frame_id);
        let tree;
        let frame = match &scoped {
            Some(id) => id.as_str(),
            None => {
                tree = self
                    .call("Page.getFrameTree", json!({}))
                    .await
                    .map_err(cdp_failed)?;
                tree["frameTree"]["frame"]["id"]
                    .as_str()
                    .ok_or_else(|| OpError::failed("cdp_error", "no main frame"))?
            }
        };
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
            context,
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
            return Err(OpError::failed(reason, helper_error(text)));
        }
        Ok(reply["result"].clone())
    }

    /// The single element matching `selector`, waiting while there is none.
    async fn unique(
        &self,
        world: &World,
        selector: &Spec,
        nth: Option<i64>,
        deadline: Instant,
    ) -> OpResult<String> {
        if let Some(n) = selector.reference() {
            return self.resolve_ref(world, n).await;
        }
        loop {
            let found = self
                .helper(
                    world,
                    None,
                    "resolve",
                    &[selector.value.clone(), json!(nth)],
                    false,
                )
                .await?;
            if let Some(id) = found["objectId"].as_str() {
                return Ok(id.to_owned());
            }
            let count = found["value"].as_u64().unwrap_or(0);
            if count > 1 {
                // Say which elements match, so the next call can name one.
                let seen = self
                    .helper(world, None, "candidates", &[selector.value.clone()], true)
                    .await
                    .map(|v| v["value"].clone())
                    .unwrap_or(Value::Null);
                let list: Vec<String> = seen
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                    .map(|(i, c)| format!("  nth={i}: {}", c.as_str().unwrap_or_default()))
                    .collect();
                let more = if list.len() < count as usize { "\n  …" } else { "" };
                return Err(OpError::failed(
                    "several_matches",
                    format!(
                        "AMBIGUOUS: the locator {selector:?} matches {count} elements (nothing was done):\n{}{more}\nPick one with .nth(i), a more precise locator, or an @ref from browserUse.snapshot().",
                        list.join("\n")
                    ),
                ));
            }
            if Instant::now() >= deadline {
                return Err(OpError::failed(
                    "not_found",
                    format!("no element matches {selector:?}{}", self.where_now().await),
                ));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// Names the page for a "not found" message: an error page or a redirect
    /// explains more than the missing element.
    async fn where_now(&self) -> String {
        let look = async {
            let url = self.read("location.href").await.ok()?;
            let title = self.read("document.title").await.ok()?;
            let title: String = title.as_str()?.chars().take(120).collect();
            Some(format!(" on {title:?} ({})", self.show_url(url.as_str()?)))
        };
        match tokio::time::timeout(Duration::from_secs(1), look).await {
            Ok(Some(page)) => page,
            _ => "; the page may already have moved on".into(),
        }
    }

    /// Waits until a unique element is visible, enabled (and editable) and
    /// actually receives a pointer at its center. Nothing is sent to the page
    /// except reads and scrolling.
    async fn ready_point(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        timeout: Duration,
        editable: bool,
    ) -> OpResult<(World, String, f64, f64)> {
        let started = Instant::now();
        let result = self.ready_point_inner(selector, nth, timeout, editable).await;
        self.extras
            .locator_wait_ms
            .fetch_add(started.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
        result
    }

    async fn ready_point_inner(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        timeout: Duration,
        editable: bool,
    ) -> OpResult<(World, String, f64, f64)> {
        let deadline = Instant::now() + timeout;
        let mut last = "";
        let mut detail = String::new();
        let mut centered = false;
        loop {
            let attempt = async {
                let world = self.world().await?;
                let element = self.unique(&world, selector, nth, Instant::now()).await?;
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
                    if state["tag"] == "select" {
                        // A <select> never becomes a text field: say so at once.
                        return Ok(Ok(Err(OpError::failed(
                            "not_editable",
                            format!("{selector:?} is a <select>; use selectOption(value) instead of fill (nothing was typed)"),
                        ))));
                    }
                    return Ok(Err(("not_editable", String::new())));
                }
                // In view but covered, as under a fixed header: try the middle once.
                if last == "covered" && !centered {
                    centered = true;
                    let _ = self.helper(&world, Some(&element), "center", &[], true).await;
                } else {
                    let _ = self
                        .call("DOM.scrollIntoViewIfNeeded", json!({"objectId": element}))
                        .await;
                }
                if !self.relocate_scope().await {
                    return Ok(Err(("not_visible", String::new())));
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
                // Positions come relative to the viewport of the process the
                // frame runs in; input goes to the top page.
                let scope = self.scoped_frame();
                let (bx, by) = scope.as_ref().map(|s| s.base).unwrap_or((0.0, 0.0));
                let x = bx + xs.iter().sum::<f64>() / xs.len().max(1) as f64;
                let y = by + ys.iter().sum::<f64>() / ys.len().max(1) as f64;
                // Inside a frame the hit test runs in the frame's own viewport.
                let (ox, oy) = scope.map(|s| s.offset).unwrap_or((0.0, 0.0));
                let hit = self
                    .helper(
                        &world,
                        Some(&element),
                        "hits",
                        &[json!(x - ox), json!(y - oy)],
                        true,
                    )
                    .await?["value"]
                    .clone();
                if hit["ok"] != true {
                    return Ok(Err((
                        "covered",
                        hit["covering"].as_str().unwrap_or("").to_owned(),
                    )));
                }
                if let Some(blocked) = self.scoped_frame().and_then(|s| s.blocked) {
                    return Ok(Err(("covered", format!("the frame is behind {blocked}"))));
                }
                if let Some(over) = self.over_frames(x, y).await? {
                    return Ok(Err(("covered", format!("{over} over its frame"))));
                }
                Ok(Ok(Ok((world, element, x, y))))
            };
            match attempt.await {
                Ok(Ok(Ok(found))) => return Ok(found),
                Ok(Ok(Err(error))) => return Err(error),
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
                    "covered" if detail.starts_with("the frame is behind") => format!("{selector:?} cannot be used: {detail}"),
                    "covered" => format!("another element ({detail}) covers {selector:?}"),
                    "disabled" => format!("{selector:?} stayed disabled"),
                    "not_editable" => format!("{selector:?} is not an editable field"),
                    "not_visible" => format!("{selector:?} stayed hidden"),
                    _ => format!(
                        "no element matches {selector:?}{}",
                        self.where_now().await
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

    /// The browser hands the mouse to a frame of another process only once it
    /// has drawn the frame where it now is; until then a click is lost
    /// without an error. A movement changes nothing: send it until it arrives.
    async fn mouse_reaches_frame(
        &self,
        world: &World,
        selector: &Spec,
        x: f64,
        y: f64,
        timeout: Duration,
    ) -> OpResult<()> {
        if self.scoped_frame().is_none_or(|scope| scope.session.is_none()) {
            return Ok(());
        }
        let deadline = Instant::now() + timeout;
        self.helper(world, None, "watchMouse", &[], true).await?;
        let mut aside = 1.0;
        loop {
            self.call("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x + aside, "y": y}))
                .await
                .map_err(cdp_failed)?;
            aside = 1.0 - aside;
            if self.helper(world, None, "mouseSeen", &[], true).await?["value"] == true {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(OpError::failed(
                    "covered",
                    format!("the frame around {selector:?} does not get the mouse (waited {} ms; nothing was clicked)", timeout.as_millis()),
                ));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    pub(crate) async fn click(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        timeout: Duration,
    ) -> OpResult<Value> {
        let (world, _element, x, y) = self.ready_point(selector, nth, timeout, false).await?;
        self.mouse_reaches_frame(&world, selector, x, y, timeout).await?;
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
        selector: &Spec,
        nth: Option<i64>,
        value: &str,
        timeout: Duration,
    ) -> OpResult<Value> {
        let (world, element, _, _) = self.ready_point(selector, nth, timeout, true).await?;
        let unknown = |error: OpError| {
            OpError::OutcomeUnknown(format!(
                "filling {selector:?} was sent but not confirmed: {error}"
            ))
        };
        // Only focus was asked for: if the document went away meanwhile,
        // nothing was typed.
        let focused = self
            .helper(&world, Some(&element), "focusAndSelect", &[], true)
            .await
            .map_err(|error| match error {
                OpError::Failed { reason: "page_changed", message } => OpError::Failed {
                    reason: "page_changed",
                    message: format!("{message}; nothing was typed into {selector:?}"),
                },
                other => unknown(other),
            })?;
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

    /// Focuses the element and presses one key (Enter, Tab, Escape, arrows,
    /// Backspace, Delete, Home, End, PageUp, PageDown, Space or one character).
    pub(crate) async fn press(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        key: &str,
        timeout: Duration,
    ) -> OpResult<Value> {
        let Some(combo) = extras::key_combo(key) else {
            return Err(OpError::not_sent(
                "invalid_argument",
                format!("press does not know the key {key:?}; use Enter, Tab, Escape, Backspace, Delete, Insert, ArrowUp/Down/Left/Right, Home, End, PageUp, PageDown, Space, F1-F12 or a single character, optionally after Control+, Shift+, Alt+, Meta+ or ControlOrMeta+"),
            ));
        };
        let (world, element, _, _) = self.ready_point(selector, nth, timeout, false).await?;
        let unknown = |what: String| {
            OpError::OutcomeUnknown(format!(
                "pressing {key} on {selector:?} was sent but not confirmed: {}",
                bounded(&what, 200)
            ))
        };
        let focused = self
            .helper(&world, Some(&element), "focus", &[], true)
            .await
            .map_err(|error| match error {
                OpError::Failed { reason: "page_changed", message } => OpError::Failed {
                    reason: "page_changed",
                    message: format!("{message}; {key} was not pressed"),
                },
                other => unknown(other.to_string()),
            })?;
        if focused["value"] != true {
            return Err(OpError::failed(
                "not_focused",
                format!("{selector:?} could not take the keyboard focus (nothing was pressed)"),
            ));
        }
        self.send_combo(&combo)
            .await
            .map_err(|e| unknown(format!("{e:#}")))?;
        Ok(Value::Null)
    }

    /// Chooses an option of a <select> by value or visible label; `by` is
    /// "value", "label" or null for either.
    pub(crate) async fn select_option(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        value: &str,
        by: &Value,
        timeout: Duration,
    ) -> OpResult<Value> {
        let (world, element, _, _) = self.ready_point(selector, nth, timeout, false).await?;
        let reply = self
            .helper(
                &world,
                Some(&element),
                "selectOption",
                &[json!(value), by.clone()],
                true,
            )
            .await
            .map_err(|e| {
                OpError::OutcomeUnknown(format!(
                    "choosing {value:?} in {selector:?} was sent but not confirmed: {e}"
                ))
            })?["value"]
            .clone();
        if reply["ok"] == true {
            return Ok(reply["value"].clone());
        }
        Err(match reply["reason"].as_str() {
            Some("no_option") => OpError::failed(
                "no_option",
                format!(
                    "{selector:?} has no option with {} {value:?}; {}s: {}",
                    by.as_str().unwrap_or("value or label"),
                    if by == "label" { "label" } else { "value" },
                    reply["options"]
                ),
            ),
            Some("disabled_option") => OpError::failed(
                "disabled",
                format!("the option {value:?} of {selector:?} is disabled"),
            ),
            _ => OpError::failed("not_select", format!("{selector:?} is not a <select>")),
        })
    }

    pub(crate) async fn text_content(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        timeout: Duration,
    ) -> OpResult<Value> {
        let world = self.world().await?;
        let element = self
            .unique(&world, selector, nth, Instant::now() + timeout)
            .await?;
        Ok(self
            .helper(&world, Some(&element), "text", &[], true)
            .await?["value"]
            .clone())
    }

    pub(crate) async fn count(&self, selector: &Spec) -> OpResult<Value> {
        let world = self.world().await?;
        if let Some(n) = selector.reference() {
            return Ok(json!(u8::from(self.resolve_ref(&world, n).await.is_ok())));
        }
        Ok(self
            .helper(&world, None, "count", &[selector.value.clone()], true)
            .await?["value"]
            .clone())
    }

    pub(crate) async fn wait_for(
        &self,
        selector: &Spec,
        nth: Option<i64>,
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
                let found = match selector.reference() {
                    Some(n) => match self.resolve_ref(&world, n).await {
                        Ok(element) => json!({"objectId": element}),
                        Err(_) => json!({"value": 0}),
                    },
                    None => {
                        self.helper(
                            &world,
                            None,
                            "resolve",
                            &[selector.value.clone(), json!(nth)],
                            false,
                        )
                        .await?
                    }
                };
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

    pub(crate) async fn goto(
        &self,
        url: &str,
        extensions: &[String],
        timeout: Duration,
    ) -> OpResult<Value> {
        let parsed = url::Url::parse(url).map_err(|_| {
            OpError::not_sent(
                "invalid_url",
                "goto needs an absolute http(s) URL or about:blank",
            )
        })?;
        let extension = parsed.scheme() == "chrome-extension";
        if extension
            && !parsed
                .host_str()
                .is_some_and(|id| extensions.iter().any(|e| e == id))
        {
            return Err(OpError::not_sent(
                "invalid_url",
                "only the pages of extensions the host loaded or allowed can be opened",
            ));
        }
        let allowed =
            extension || matches!(parsed.scheme(), "http" | "https") || url == "about:blank";
        if !allowed {
            return Err(OpError::not_sent(
                "invalid_url",
                format!(
                    "native Browser only navigates to http:, https: or about:blank, not {}:",
                    parsed.scheme()
                ),
            ));
        }
        if self.goto_part(&parsed).await? {
            return Ok(Value::Null);
        }
        let before = tokio::time::timeout(Duration::from_secs(2), self.main_loader())
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|id| !id.is_empty());
        let navigate = self.call("Page.navigate", json!({"url": url}));
        let reply = match tokio::time::timeout(timeout, navigate).await {
            Ok(Ok(reply)) => reply,
            // A slow server can outlast the command's own limit. The page is
            // only read here; nothing is sent again.
            Ok(Err(_)) if self.arrived(&parsed, before.as_deref()).await => json!({}),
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
        // Wait for the new document (not the old one) to finish loading. The
        // page may send the browser on while it still loads, for example after
        // a sign-in; then the document it chose counts.
        loop {
            let current = match &loader {
                Some(loader) => self
                    .call("Page.getFrameTree", json!({}))
                    .await
                    .ok()
                    .is_some_and(|tree| {
                        let now = tree["frameTree"]["frame"]["loaderId"].as_str();
                        now == Some(loader)
                            || before.is_some() && now.is_some() && now != before.as_deref()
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
                    "load_timeout",
                    format!(
                        "the page was opened but did not finish loading within {} ms; look at it before opening it again",
                        timeout.as_millis()
                    ),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Some(check) = self.verification().await {
            return Err(human_check(&check));
        }
        Ok(Value::Null)
    }

    /// Goes to another `#part` of the page that is open, like a click on such a
    /// link. No document loads then, and the CDP client would wait for one
    /// until it times out. `false`: `wanted` is another page, nothing was sent.
    async fn goto_part(&self, wanted: &url::Url) -> OpResult<bool> {
        let here = || async {
            let read = self.call(
                "Runtime.evaluate",
                json!({"expression": "location.href", "returnByValue": true}),
            );
            let reply = tokio::time::timeout(Duration::from_secs(2), read).await.ok()?.ok()?;
            url::Url::parse(reply["result"]["value"].as_str()?).ok()
        };
        let Some(open) = here().await else {
            return Ok(false);
        };
        let page = |url: &url::Url| {
            let mut url = url.clone();
            url.set_fragment(None);
            url
        };
        // Without a part the page is loaded again.
        if wanted.fragment().is_none() || page(&open) != page(wanted) {
            return Ok(false);
        }
        if open == *wanted {
            return Ok(true);
        }
        self.call(
            "Runtime.evaluate",
            json!({"expression": format!("location.assign({})", json!(wanted.as_str())), "userGesture": true}),
        )
        .await
        .map_err(|e| {
            OpError::OutcomeUnknown(format!(
                "navigation was sent but not confirmed: {}",
                bounded(&format!("{e:#}"), 200)
            ))
        })?;
        let deadline = Instant::now() + Duration::from_secs(3);
        // The page may replace the part at once by another one of its own.
        while here().await.is_none_or(|now| now == open) {
            if Instant::now() >= deadline {
                return Err(OpError::OutcomeUnknown(
                    "navigation within the page was sent but its address did not change".into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        Ok(true)
    }

    /// Whether a navigation that got no answer still opened a new, fully
    /// loaded document of the requested origin. A redirect to another origin
    /// stays unconfirmed.
    async fn arrived(&self, wanted: &url::Url, before: Option<&str>) -> bool {
        let Some(before) = before else {
            return false;
        };
        let look = async {
            loop {
                if self.main_loader().await.is_ok_and(|now| !now.is_empty() && now != before) {
                    let state = self
                        .call(
                            "Runtime.evaluate",
                            json!({"expression": "[location.origin, document.readyState]", "returnByValue": true}),
                        )
                        .await
                        .unwrap_or_default();
                    let state = &state["result"]["value"];
                    if state[0] == wanted.origin().ascii_serialization() && state[1] == "complete" {
                        return;
                    }
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(3), look)
            .await
            .is_ok()
    }

    /// The human verification the page shows, if any. Reads only.
    pub(crate) async fn verification(&self) -> Option<Value> {
        let world = self.world().await.ok()?;
        let found = self
            .helper(&world, None, "verification", &[], true)
            .await
            .ok()?["value"]
            .clone();
        found.is_object().then_some(found)
    }

    /// Where a sign-in stands, as one fixed word (see [`sign_in_word`]). It
    /// never carries page text, a value or an address, so it may be shown
    /// even after a call that used Vault values. It waits, without input,
    /// until two looks in a row agree or `wait` runs out.
    pub(crate) async fn sign_in_state(&self, wait: Duration) -> OpResult<Value> {
        let deadline = Instant::now() + wait;
        let mut last: Option<&'static str> = None;
        loop {
            let word = match self.probe_frames(Value::Null, deadline).await {
                Ok(flags) => sign_in_word(&flags, flags["human"] == true),
                // The document is being replaced: look again.
                Err(_) => "redirecting",
            };
            let settled = last == Some(word) && word != "redirecting";
            if settled || Instant::now() >= deadline {
                return Ok(json!({"state": word}));
            }
            last = Some(word);
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    /// Read each visible frame once. Cross-origin documents can share a
    /// renderer; a separate CDP session is not a test for reachability.
    async fn probe_frames(&self, conditions: Value, deadline: Instant) -> OpResult<Value> {
        let _restore = RestoreScope(self, self.scoped_frame());
        let mut pending = std::collections::VecDeque::from([(None, Vec::<Value>::new())]);
        let mut flags = json!({});
        let mut remaining = 30;
        while let Some((parent, path)) = pending.pop_front() {
            *self.extras.scope.lock().unwrap() = parent;
            let probe = async {
                if let Some(hop) = path.last() {
                    let spec = Spec::parse(hop)?;
                    let world = self.world().await?;
                    let element = self
                        .unique(&world, &spec, hop["nth"].as_i64(), Instant::now())
                        .await?;
                    self.scope_frame(&element, "the frame", false).await?;
                }
                let world = self.world().await?;
                let data = self
                    .helper(
                        &world,
                        None,
                        "probe",
                        std::slice::from_ref(&conditions),
                        true,
                    )
                    .await?;
                Ok::<_, OpError>((world, data["value"].clone()))
            }
            .await;
            let (world, data) = match probe {
                Ok(pair) => pair,
                Err(e) if path.is_empty() || e.reason() == "invalid_selector" => return Err(e),
                Err(_) => continue,
            };
            if let Some(index) = data["matched"].as_u64() {
                let mut found = json!({"index": index, "frame": path});
                let node = self
                    .helper(&world, None, "matchedElement", &[], false)
                    .await?;
                if let Some(el) = node["objectId"].as_str() {
                    let frame_id = match self.scoped_frame() {
                        Some(s) => s.frame_id,
                        None => self.main_frame_id().await?,
                    };
                    if let Some(n) = self.element_ref(el, &path, &frame_id).await {
                        found["ref"] = json!(format!("@{n}"));
                    }
                }
                return Ok(found);
            }
            if conditions.is_null() {
                if path.is_empty() {
                    flags = data["flags"].clone();
                } else {
                    merge_sign_in(&mut flags, &data["flags"]);
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            if path.len() < 6 {
                for hop in data["hops"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(remaining)
                {
                    let mut child = path.clone();
                    child.push(hop.clone());
                    pending.push_back((self.scoped_frame(), child));
                    remaining -= 1;
                }
            }
        }
        Ok(flags)
    }

    pub(crate) async fn frame_info(&self) -> OpResult<Value> {
        let world = self.world().await?;
        let mut info = self.helper(&world, None, "frameInfo", &[], true).await?["value"].clone();
        info["url"] = json!(self.show_url(info["url"].as_str().unwrap_or_default()));
        Ok(info)
    }

    /// Waits, without sending any input, until a person has completed the
    /// page's human verification in this browser.
    pub(crate) async fn resume_after_verification(&self, timeout: Duration) -> OpResult<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.verification().await {
                None => {
                    let url = self.read("location.href").await?;
                    let title = self.read("document.title").await?;
                    return Ok(json!({"cleared": true, "url": self.show_url(url.as_str().unwrap_or_default()), "title": title}));
                }
                Some(check) if Instant::now() >= deadline => {
                    return Err(OpError::failed(
                        "human_verification",
                        format!(
                            "the human verification is still there after {} ms ({}); nothing was clicked",
                            timeout.as_millis(),
                            check["detail"].as_str().unwrap_or("challenge")
                        ),
                    ))
                }
                Some(_) => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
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
        self.capture(dir, name, json!({"format": "png"})).await
    }

    async fn capture(&self, dir: &Path, name: &str, params: Value) -> OpResult<Value> {
        let shot = self
            .call("Page.captureScreenshot", params)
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
        let verification = self.verification().await;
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
            state["url"] = json!(self.show_url(url));
        }
        if let Some(check) = verification {
            state["humanVerification"] = check;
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

/// The address as the model may see it: business parameters and routes
/// stay, credentials and user info go (see [`crate::privacy`]). Nothing here
/// becomes a reusable variable; a page's own driver uses `show_url` for that.
pub fn redact_url(url: &str) -> String {
    crate::privacy::mask_url(url)
}

impl Driver {
    /// An address of this session's pages as the model may see it.
    pub(crate) fn show_url(&self, url: &str) -> String {
        self.mask.lock().unwrap().mask_url(url)
    }
}

/// One frame was read. Its own children still need to be reached.
fn merge_sign_in(flags: &mut Value, child: &Value) {
    if let Some(map) = child.as_object() {
        for (key, value) in map {
            if value == &Value::Bool(true) {
                flags[key.as_str()] = json!(true);
            }
        }
    }
    let left = flags["unreached"].as_u64().unwrap_or(0).saturating_sub(1);
    flags["unreached"] = json!(left + child["unreached"].as_u64().unwrap_or(0));
}

/// A missing form is never reported as success, and a page with frames that
/// could not be read is `unknown` rather than "no form".
pub(crate) fn sign_in_word(flags: &Value, human: bool) -> &'static str {
    let on = |key: &str| flags[key] == true;
    if human {
        return "human_verification_required";
    }
    if on("limited") {
        return "rate_limited";
    }
    if on("browserRejected") {
        return "browser_rejected";
    }
    if on("rejected") && on("code") {
        return "verification_rejected";
    }
    if on("rejected") && (on("password") || on("account")) {
        return "credentials_rejected";
    }
    if on("failed") {
        return "authentication_failed";
    }
    if on("code") {
        return if on("email") {
            "email_verification_required"
        } else if on("sms") {
            "sms_verification_required"
        } else if on("app") {
            "authenticator_required"
        } else {
            "verification_required"
        };
    }
    if on("password") && on("account") {
        return "credentials_required";
    }
    if on("password") {
        return "password_required";
    }
    if on("account") {
        return "account_required";
    }
    if on("device") {
        return "device_approval_required";
    }
    if flags["unreached"].as_u64().unwrap_or(0) > 0 {
        return "unknown";
    }
    if on("loading") {
        return "redirecting";
    }
    "sign_in_form_not_detected"
}

/// The failure a script sees when a page waits for a person.
fn human_check(check: &Value) -> OpError {
    OpError::failed(
        "human_verification",
        format!(
            "the page asks a person to prove they are human ({}). Nothing was clicked or solved. Ask a person to complete it in this browser window, then call browserUse.resumeAfterVerification()",
            check["detail"].as_str().unwrap_or("challenge")
        ),
    )
}

/// Key name, DOM code, Windows virtual key code and the text a key types.
fn key_spec(key: &str) -> Option<(String, String, u32, String)> {
    let named = |name: &str, code: &str, vk: u32, text: &str| {
        Some((name.to_owned(), code.to_owned(), vk, text.to_owned()))
    };
    match key {
        "Enter" => named("Enter", "Enter", 13, "\r"),
        "Tab" => named("Tab", "Tab", 9, ""),
        "Escape" => named("Escape", "Escape", 27, ""),
        "Backspace" => named("Backspace", "Backspace", 8, ""),
        "Delete" => named("Delete", "Delete", 46, ""),
        "ArrowUp" => named("ArrowUp", "ArrowUp", 38, ""),
        "ArrowDown" => named("ArrowDown", "ArrowDown", 40, ""),
        "ArrowLeft" => named("ArrowLeft", "ArrowLeft", 37, ""),
        "ArrowRight" => named("ArrowRight", "ArrowRight", 39, ""),
        "Home" => named("Home", "Home", 36, ""),
        "End" => named("End", "End", 35, ""),
        "PageUp" => named("PageUp", "PageUp", 33, ""),
        "PageDown" => named("PageDown", "PageDown", 34, ""),
        "Space" | " " => named(" ", "Space", 32, " "),
        "Insert" => named("Insert", "Insert", 45, ""),
        "F1" => named("F1", "F1", 112, ""),
        "F2" => named("F2", "F2", 113, ""),
        "F3" => named("F3", "F3", 114, ""),
        "F4" => named("F4", "F4", 115, ""),
        "F5" => named("F5", "F5", 116, ""),
        "F6" => named("F6", "F6", 117, ""),
        "F7" => named("F7", "F7", 118, ""),
        "F8" => named("F8", "F8", 119, ""),
        "F9" => named("F9", "F9", 120, ""),
        "F10" => named("F10", "F10", 121, ""),
        "F11" => named("F11", "F11", 122, ""),
        "F12" => named("F12", "F12", 123, ""),
        _ => {
            let mut chars = key.chars();
            let c = chars.next()?;
            if chars.next().is_some() || c.is_control() {
                return None;
            }
            let (code, vk) = if c.is_ascii_alphabetic() {
                (
                    format!("Key{}", c.to_ascii_uppercase()),
                    c.to_ascii_uppercase() as u32,
                )
            } else if c.is_ascii_digit() {
                (format!("Digit{c}"), c as u32)
            } else {
                (String::new(), 0)
            };
            Some((c.to_string(), code, vk, c.to_string()))
        }
    }
}

/// Puts files built from bytes into a file input and tells the page, as a
/// person's choice in the file chooser would.
const PUT_FILES: &str = "function(files) { const list = new DataTransfer(); for (const f of files) { const raw = atob(f.data); const bytes = new Uint8Array(raw.length); for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i); list.items.add(new File([bytes], f.name, { type: f.type })); } this.files = list.files; this.dispatchEvent(new Event('input', { bubbles: true, composed: true })); this.dispatchEvent(new Event('change', { bubbles: true })); return this.files.length; }";

/// A content type from the file name, for files built in the page.
fn mime_of(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "txt" | "log" | "bak" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "xml" => "application/xml",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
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

/// Operations added for parity with the dsb script surface: reads, checks,
/// hover, double click, typing, keyboard, history, waits, assertions,
/// content and element-scoped evaluate and screenshots.
impl Driver {
    /// Reads one element. `is*` reads do not wait for the element.
    pub(crate) async fn read_element(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        what: &str,
        arg: Option<&str>,
        timeout: Duration,
    ) -> OpResult<Value> {
        if !matches!(
            what,
            "innerText"
                | "innerHTML"
                | "getAttribute"
                | "inputValue"
                | "isVisible"
                | "isEnabled"
                | "isChecked"
                | "inspect"
                | "boundingBox"
        ) {
            return Err(OpError::not_sent(
                "unsupported",
                format!("{what} is not a supported read"),
            ));
        }
        let quick = what.starts_with("is");
        let world = self.world().await?;
        let deadline = if quick {
            Instant::now()
        } else {
            Instant::now() + timeout
        };
        let element = match self.unique(&world, selector, nth, deadline).await {
            Ok(element) => element,
            Err(OpError::Failed {
                reason: "not_found",
                ..
            }) if what == "isVisible" => return Ok(json!(false)),
            Err(error) => return Err(error),
        };
        if what == "inspect" {
            let mut info = self
                .helper(&world, Some(&element), "inspect", &[], true)
                .await?["value"]
                .clone();
            if self.scoped_frame().is_some_and(|s| s.blocked.is_some()) {
                info["covered"] = json!(true);
                info["actionable"] = json!(false);
            }
            return Ok(info);
        }
        Ok(self
            .helper(
                &world,
                Some(&element),
                "read",
                &[json!(what), json!(arg)],
                true,
            )
            .await?["value"]
            .clone())
    }

    /// Sets a checkbox or radio by clicking it only when its state differs,
    /// then confirms the new state.
    pub(crate) async fn set_checked(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        checked: bool,
        timeout: Duration,
    ) -> OpResult<Value> {
        let world = self.world().await?;
        let element = self
            .unique(&world, selector, nth, Instant::now() + timeout)
            .await?;
        let now = self
            .helper(
                &world,
                Some(&element),
                "read",
                &[json!("isChecked"), Value::Null],
                true,
            )
            .await?["value"]
            .clone();
        if now.is_null() {
            return Err(OpError::failed(
                "not_checkable",
                format!("{selector:?} is not a checkbox or radio (nothing was clicked)"),
            ));
        }
        if now == json!(checked) {
            return Ok(Value::Null);
        }
        self.click_count(selector, nth, timeout, 1).await?;
        let world = self
            .world()
            .await
            .map_err(|e| unknown_after("checking", selector, e))?;
        let element = self
            .unique(&world, selector, nth, Instant::now())
            .await
            .map_err(|e| unknown_after("checking", selector, e))?;
        let after = self
            .helper(
                &world,
                Some(&element),
                "read",
                &[json!("isChecked"), Value::Null],
                true,
            )
            .await
            .map_err(|e| unknown_after("checking", selector, e))?["value"]
            .clone();
        if after != json!(checked) {
            return Err(OpError::Failed {
                reason: "state_mismatch",
                message: format!("after the click, {selector:?} is still {}; the page may handle it differently, check before any retry", if checked { "unchecked" } else { "checked" }),
            });
        }
        Ok(Value::Null)
    }

    /// Moves the mouse onto the element (menus, tooltips).
    pub(crate) async fn hover(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        timeout: Duration,
    ) -> OpResult<Value> {
        let (world, _element, x, y) = self.ready_point(selector, nth, timeout, false).await?;
        self.mouse_reaches_frame(&world, selector, x, y, timeout).await?;
        self.call(
            "Input.dispatchMouseEvent",
            json!({"type": "mouseMoved", "x": x, "y": y}),
        )
        .await
        .map_err(|e| {
            OpError::OutcomeUnknown(format!(
                "hover on {selector:?} was sent but not confirmed: {}",
                bounded(&format!("{e:#}"), 200)
            ))
        })?;
        Ok(Value::Null)
    }

    /// A click with `count` presses (2 = double click).
    pub(crate) async fn click_count(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        timeout: Duration,
        count: u32,
    ) -> OpResult<Value> {
        let (world, _element, x, y) = self.ready_point(selector, nth, timeout, false).await?;
        self.mouse_reaches_frame(&world, selector, x, y, timeout).await?;
        let mut events = vec![json!({"type": "mouseMoved", "x": x, "y": y})];
        for n in 1..=count {
            for kind in ["mousePressed", "mouseReleased"] {
                events.push(json!({"type": kind, "x": x, "y": y, "button": "left", "buttons": if kind == "mousePressed" { 1 } else { 0 }, "clickCount": n}));
            }
        }
        for event in events {
            self.call("Input.dispatchMouseEvent", event)
                .await
                .map_err(|e| {
                    OpError::OutcomeUnknown(format!(
                        "click on {selector:?} was sent but not confirmed: {}",
                        bounded(&format!("{e:#}"), 200)
                    ))
                })?;
        }
        Ok(Value::Null)
    }

    /// Types `text` key by key into the element, after the existing value
    /// (unlike fill, which replaces it). For fields that react to keystrokes.
    pub(crate) async fn type_text(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        text: &str,
        timeout: Duration,
    ) -> OpResult<Value> {
        if text.chars().count() > 10_000 {
            return Err(OpError::not_sent(
                "invalid_argument",
                "type takes at most 10000 characters; use fill for long text",
            ));
        }
        let (world, element, _, _) = self.ready_point(selector, nth, timeout, true).await?;
        let focused = self
            .helper(&world, Some(&element), "focus", &[], true)
            .await
            .map_err(|e| unknown_after("typing into", selector, e))?;
        if focused["value"] != true {
            return Err(OpError::failed(
                "not_focused",
                format!("{selector:?} could not take the keyboard focus (nothing was typed)"),
            ));
        }
        self.type_keys(text)
            .await
            .map_err(|e| unknown_after("typing into", selector, e))?;
        Ok(Value::Null)
    }

    async fn type_keys(&self, text: &str) -> OpResult<()> {
        for c in text.chars() {
            let key = match c {
                '\n' => "Enter".to_owned(),
                '\t' => "Tab".to_owned(),
                c => c.to_string(),
            };
            self.press_spec(&key).await?;
        }
        Ok(())
    }

    /// Sends one key to whatever has the focus.
    async fn press_spec(&self, key: &str) -> OpResult<()> {
        let combo = extras::key_combo(key)
            .ok_or_else(|| OpError::not_sent("invalid_argument", format!("unknown key {key:?}")))?;
        self.send_combo(&combo).await.map_err(cdp_failed)
    }

    /// page.keyboard.press / type: to the focused element, whatever it is.
    pub(crate) async fn keyboard(&self, op: &str, text: &str) -> OpResult<Value> {
        if op == "press" && extras::key_combo(text).is_none() {
            return Err(OpError::not_sent(
                "invalid_argument",
                format!("press does not know the key {text:?}"),
            ));
        }
        if op == "type" && text.chars().count() > 10_000 {
            return Err(OpError::not_sent(
                "invalid_argument",
                "keyboard.type takes at most 10000 characters",
            ));
        }
        let sent = if op == "press" {
            self.press_spec(text).await
        } else {
            self.type_keys(text).await
        };
        sent.map_err(|e| {
            OpError::OutcomeUnknown(format!("keyboard input was sent but not confirmed: {e}"))
        })?;
        Ok(Value::Null)
    }

    /// goBack, goForward and reload, waiting for the new document.
    pub(crate) async fn history(&self, which: &str, timeout: Duration) -> OpResult<Value> {
        let before = self.loader().await;
        let before_url = self.read("location.href").await.ok();
        let sent = match which {
            "reload" => self.call("Page.reload", json!({})).await.map(|_| true),
            _ => {
                let history = self
                    .call("Page.getNavigationHistory", json!({}))
                    .await
                    .map_err(cdp_failed)?;
                let index = history["currentIndex"].as_i64().unwrap_or(0);
                let target = if which == "goBack" {
                    index - 1
                } else {
                    index + 1
                };
                match history["entries"]
                    .as_array()
                    .and_then(|e| e.get(target as usize))
                    .filter(|_| target >= 0)
                {
                    None => return Ok(Value::Null),
                    Some(entry) => self
                        .call(
                            "Page.navigateToHistoryEntry",
                            json!({"entryId": entry["id"]}),
                        )
                        .await
                        .map(|_| true),
                }
            }
        };
        if let Err(error) = sent {
            return Err(OpError::OutcomeUnknown(format!(
                "{which} was sent but not confirmed: {}",
                bounded(&format!("{error:#}"), 200)
            )));
        }
        let deadline = Instant::now() + timeout;
        loop {
            // A new document has a new loader; a same-document entry
            // (pushState) keeps the loader but changes the URL.
            let changed = self.loader().await != before
                || self.read("location.href").await.ok() != before_url;
            let ready = self.read("document.readyState").await.ok();
            if changed && ready.as_ref().and_then(Value::as_str) == Some("complete") {
                break;
            }
            if Instant::now() >= deadline {
                return Err(OpError::failed(
                    "load_timeout",
                    format!(
                        "{which} was sent but the page did not finish loading within {} ms; look at it before going on",
                        timeout.as_millis()
                    ),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Some(check) = self.verification().await {
            return Err(human_check(&check));
        }
        Ok(Value::Null)
    }

    async fn loader(&self) -> Option<String> {
        self.call("Page.getFrameTree", json!({}))
            .await
            .ok()
            .and_then(|t| {
                t["frameTree"]["frame"]["loaderId"]
                    .as_str()
                    .map(str::to_owned)
            })
    }

    /// Waits until the URL matches: exact text, a glob with * and **, or a RegExp.
    pub(crate) async fn wait_for_url(&self, pattern: &Value, timeout: Duration) -> OpResult<Value> {
        let shown = pattern_label(pattern)?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(world) = self.world().await {
                if self
                    .helper(&world, None, "urlMatches", &[pattern.clone()], true)
                    .await
                    .map(|r| r["value"] == true)
                    .unwrap_or(false)
                    && self
                        .read("document.readyState")
                        .await
                        .ok()
                        .as_ref()
                        .and_then(Value::as_str)
                        != Some("loading")
                {
                    return Ok(Value::Null);
                }
            }
            if Instant::now() >= deadline {
                let now = self.read("location.href").await.unwrap_or_default();
                return Err(OpError::failed(
                    "timeout",
                    format!(
                        "the URL did not match {shown} within {} ms (now {})",
                        timeout.as_millis(),
                        self.show_url(now.as_str().unwrap_or_default())
                    ),
                ));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    pub(crate) async fn wait_for_load_state(
        &self,
        state: &str,
        timeout: Duration,
    ) -> OpResult<Value> {
        let accept: &[&str] = match state {
            "load" => &["complete"],
            "domcontentloaded" => &["interactive", "complete"],
            _ => return Err(OpError::not_sent(
                "invalid_argument",
                "waitForLoadState takes load or domcontentloaded (networkidle is not supported)",
            )),
        };
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(ready) = self
                .read("document.readyState")
                .await
                .ok()
                .as_ref()
                .and_then(Value::as_str)
            {
                if accept.contains(&ready) {
                    return Ok(Value::Null);
                }
            }
            if Instant::now() >= deadline {
                return Err(OpError::failed(
                    "timeout",
                    format!(
                        "the page did not reach {state} within {} ms",
                        timeout.as_millis()
                    ),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// expect(locator|page).matcher(expected): repeated observations until the
    /// assertion holds or the time is up. Never acts on the page.
    pub(crate) async fn expect(
        &self,
        target: Option<(&Spec, Option<i64>)>,
        matcher: &str,
        expected: &Value,
        negate: bool,
        timeout: Duration,
    ) -> OpResult<Value> {
        const LOCATOR: &[&str] = &[
            "toBeVisible",
            "toBeHidden",
            "toBeEnabled",
            "toBeDisabled",
            "toBeChecked",
            "toBeFocused",
            "toBeEditable",
            "toBeEmpty",
            "toBeAttached",
            "toHaveText",
            "toContainText",
            "toHaveValue",
            "toHaveCount",
            "toHaveAttribute",
            "toHaveClass",
        ];
        const PAGE: &[&str] = &["toHaveURL", "toHaveTitle"];
        let known = if target.is_some() { LOCATOR } else { PAGE };
        if !known.contains(&matcher) {
            return Err(OpError::not_sent(
                "unsupported",
                format!(
                    "expect(...).{matcher} is not supported; supported: {}",
                    known.join(", ")
                ),
            ));
        }
        let deadline = Instant::now() + timeout;
        let mut last = json!(null);
        loop {
            let observed = async {
                let world = self.world().await?;
                let reply = match target {
                    Some((spec, _)) if spec.reference().is_some() => {
                        let n = spec.reference().unwrap_or_default();
                        match self.resolve_ref(&world, n).await {
                            Ok(element) => {
                                self.helper(
                                    &world,
                                    Some(&element),
                                    "assess",
                                    &[Value::Null, Value::Null, json!(matcher), expected.clone()],
                                    true,
                                )
                                .await?
                            }
                            // A reference whose element is gone counts as absent.
                            Err(_) => json!({"value": {
                                "pass": matches!(matcher, "toBeHidden") || (matcher == "toHaveCount" && *expected == json!(0)),
                                "actual": "absent",
                            }}),
                        }
                    }
                    Some((spec, nth)) => {
                        self.helper(
                            &world,
                            None,
                            "assess",
                            &[
                                spec.value.clone(),
                                json!(nth),
                                json!(matcher),
                                expected.clone(),
                            ],
                            true,
                        )
                        .await?
                    }
                    None => {
                        self.helper(
                            &world,
                            None,
                            "assessPage",
                            &[json!(matcher), expected.clone()],
                            true,
                        )
                        .await?
                    }
                };
                Ok::<Value, OpError>(reply["value"].clone())
            }
            .await;
            match observed {
                Ok(seen) => {
                    if seen["pass"].as_bool() == Some(!negate) {
                        return Ok(Value::Null);
                    }
                    last = seen;
                }
                Err(OpError::Failed {
                    reason: "page_changed" | "cdp_error",
                    ..
                }) => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                let what = match target {
                    Some((spec, _)) => format!("{spec:?}"),
                    None => "the page".to_owned(),
                };
                let mut actual = last["actual"].to_string();
                if matcher == "toHaveURL" {
                    actual = format!(
                        "{:?}",
                        self.show_url(last["actual"].as_str().unwrap_or_default())
                    );
                }
                let strict = if last["strict"] == true {
                    "; the locator matches several elements, narrow it or use nth()"
                } else {
                    ""
                };
                return Err(OpError::failed(
                    "assertion_failed",
                    format!(
                        "expect({what}){}.{matcher} failed after {} ms: actual {actual}{strict}",
                        if negate { ".not" } else { "" },
                        timeout.as_millis()
                    ),
                ));
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// The document's HTML, at most 500 000 characters.
    pub(crate) async fn content(&self) -> OpResult<Value> {
        let world = self.world().await?;
        Ok(self.helper(&world, None, "content", &[], true).await?["value"].clone())
    }

    /// locator.evaluate(fn, arg): fn(element, arg) in the isolated world
    /// (the DOM, not the page's own scripts).
    pub(crate) async fn element_evaluate(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        source: &str,
        arg: Option<&Value>,
        timeout: Duration,
    ) -> OpResult<Value> {
        let world = self.world().await?;
        let element = self
            .unique(&world, selector, nth, Instant::now() + timeout)
            .await?;
        let mut arguments = vec![];
        if let Some(arg) = arg {
            arguments.push(json!({"value": arg}));
        }
        let call = self.call(
            "Runtime.callFunctionOn",
            json!({
                "objectId": element,
                "functionDeclaration": format!("function(arg) {{ return ({source}\n)(this, arg); }}"),
                "arguments": arguments,
                "returnByValue": true,
                "awaitPromise": true,
            }),
        );
        let reply = match tokio::time::timeout(
            PAGE_CALL_LIMIT.min(timeout.max(Duration::from_secs(1))),
            call,
        )
        .await
        {
            Ok(Ok(reply)) => reply,
            Ok(Err(e)) => {
                return Err(OpError::OutcomeUnknown(format!(
                    "locator.evaluate was sent but not confirmed: {}",
                    bounded(&format!("{e:#}"), 200)
                )))
            }
            Err(_) => {
                return Err(OpError::OutcomeUnknown(
                    "locator.evaluate did not finish in time".into(),
                ))
            }
        };
        if let Some(details) = reply.get("exceptionDetails") {
            let text = details["exception"]["description"]
                .as_str()
                .or(details["text"].as_str())
                .unwrap_or("error");
            return Err(OpError::failed(
                "page_exception",
                bounded(text.lines().next().unwrap_or(text), 300),
            ));
        }
        Ok(reply["result"]["value"].clone())
    }

    /// Puts host-approved local files into one `<input type=file>`. The
    /// paths were checked against the host's upload folder by the caller.
    pub(crate) async fn set_input_files(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        files: &[crate::UploadFile],
        local: bool,
        timeout: Duration,
    ) -> OpResult<Value> {
        let world = self.world().await?;
        let element = self
            .unique(&world, selector, nth, Instant::now() + timeout)
            .await?;
        let kind = self
            .call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": element,
                    "functionDeclaration": "function() { if (!(this instanceof HTMLInputElement) || this.type !== 'file') return 'other'; if (this.disabled) return 'disabled'; return this.multiple ? 'multiple' : 'single'; }",
                    "returnByValue": true,
                }),
            )
            .await
            .map_err(|e| OpError::not_sent("cdp_error", bounded(&format!("{e:#}"), 200)))?;
        match kind["result"]["value"].as_str() {
            Some("multiple") => {}
            Some("single") if files.len() <= 1 => {}
            Some("single") => {
                return Err(OpError::not_sent(
                    "invalid_argument",
                    format!("{selector:?} takes one file, not {}", files.len()),
                ))
            }
            Some("disabled") => {
                return Err(OpError::failed(
                    "disabled",
                    format!("{selector:?} is disabled"),
                ))
            }
            _ => {
                return Err(OpError::failed(
                    "not_file_input",
                    format!("{selector:?} is not an <input type=file>"),
                ))
            }
        }
        let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
        let call = if local {
            // The browser reads this machine's disk: hand it the paths.
            let paths: Vec<String> = files
                .iter()
                .map(|f| f.path.to_string_lossy().into_owned())
                .collect();
            self.call(
                "DOM.setFileInputFiles",
                json!({"files": paths, "objectId": element}),
            )
        } else {
            // A browser elsewhere cannot open these paths: build the files in
            // the page from their bytes, as a person's file chooser would.
            use base64::Engine;
            let mut payload = Vec::with_capacity(files.len());
            for file in files {
                let data = std::fs::read(&file.path).map_err(|_| {
                    OpError::not_sent("file_not_found", format!("{:?} cannot be read", file.name))
                })?;
                payload.push(json!({
                    "name": file.name,
                    "type": mime_of(&file.name),
                    "data": base64::engine::general_purpose::STANDARD.encode(data),
                }));
            }
            self.call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": element,
                    "functionDeclaration": PUT_FILES,
                    "arguments": [{"value": payload}],
                    "returnByValue": true,
                }),
            )
        };
        match tokio::time::timeout(timeout.max(Duration::from_secs(5)), call).await {
            Ok(Ok(reply)) if reply.get("exceptionDetails").is_none() => {
                Ok(json!({"files": names, "via": if local { "path" } else { "page" }}))
            }
            Ok(Ok(reply)) => Err(OpError::OutcomeUnknown(format!(
                "the files were sent but the page reported an error: {}",
                bounded(
                    reply["exceptionDetails"]["exception"]["description"]
                        .as_str()
                        .unwrap_or("error"),
                    200
                )
            ))),
            Ok(Err(e)) => Err(OpError::OutcomeUnknown(format!(
                "the files were sent but not confirmed: {}",
                bounded(&format!("{e:#}"), 200)
            ))),
            Err(_) => Err(OpError::OutcomeUnknown(
                "the files were sent but Chrome did not answer in time".into(),
            )),
        }
    }

    /// A screenshot of the full page or of one element's box.
    pub(crate) async fn screenshot_area(
        &self,
        dir: &Path,
        name: &str,
        element: Option<(&Spec, Option<i64>)>,
        full_page: bool,
        timeout: Duration,
    ) -> OpResult<Value> {
        let mut params = json!({"format": "png"});
        if let Some((selector, nth)) = element {
            let world = self.world().await?;
            let id = self
                .unique(&world, selector, nth, Instant::now() + timeout)
                .await?;
            let _ = self
                .call("DOM.scrollIntoViewIfNeeded", json!({"objectId": id}))
                .await;
            let r = self
                .helper(
                    &world,
                    Some(&id),
                    "read",
                    &[json!("boundingBox"), Value::Null],
                    true,
                )
                .await?["value"]
                .clone();
            let metrics = self
                .call("Page.getLayoutMetrics", json!({}))
                .await
                .map_err(cdp_failed)?;
            let (sx, sy) = (
                metrics["cssVisualViewport"]["pageX"]
                    .as_f64()
                    .unwrap_or(0.0),
                metrics["cssVisualViewport"]["pageY"]
                    .as_f64()
                    .unwrap_or(0.0),
            );
            let (w, h) = (
                r["width"].as_f64().unwrap_or(0.0),
                r["height"].as_f64().unwrap_or(0.0),
            );
            if w < 1.0 || h < 1.0 {
                return Err(OpError::failed(
                    "not_visible",
                    format!("{selector:?} has no visible box to capture"),
                ));
            }
            // Inside a frame the box is relative to the frame's own viewport.
            self.relocate_scope().await;
            let (ox, oy) = self.scoped_frame().map(|s| s.offset).unwrap_or((0.0, 0.0));
            params["clip"] = json!({"x": r["x"].as_f64().unwrap_or(0.0) + ox + sx, "y": r["y"].as_f64().unwrap_or(0.0) + oy + sy, "width": w, "height": h, "scale": 1});
            // Capturing beyond the viewport resizes it, which blanks frames
            // that run in their own process; an element in view needs none.
            let (vw, vh) = (
                metrics["cssVisualViewport"]["clientWidth"].as_f64().unwrap_or(0.0),
                metrics["cssVisualViewport"]["clientHeight"].as_f64().unwrap_or(0.0),
            );
            let (x, y) = (r["x"].as_f64().unwrap_or(0.0) + ox, r["y"].as_f64().unwrap_or(0.0) + oy);
            if x < 0.0 || y < 0.0 || x + w > vw || y + h > vh {
                params["captureBeyondViewport"] = json!(true);
            }
        } else if full_page {
            let metrics = self
                .call("Page.getLayoutMetrics", json!({}))
                .await
                .map_err(cdp_failed)?;
            let size = &metrics["cssContentSize"];
            let (w, h) = (
                size["width"].as_f64().unwrap_or(1280.0),
                size["height"].as_f64().unwrap_or(900.0).min(20_000.0),
            );
            params["clip"] = json!({"x": 0, "y": 0, "width": w, "height": h, "scale": 1});
            params["captureBeyondViewport"] = json!(true);
        }
        self.capture(dir, name, params).await
    }
}

fn helper_error(text: &str) -> String {
    let mut message = bounded(text.lines().next().unwrap_or(text), 300);
    if text.contains("is not a valid selector") && text.contains(":has-text(") {
        message.push_str(" :has-text() is not CSS. Use page.getByText('text') or page.getByRole('button', {name: 'text'}).");
    }
    message
}

fn unknown_after(what: &str, selector: &Spec, error: OpError) -> OpError {
    OpError::OutcomeUnknown(format!(
        "{what} {selector:?} was sent but not confirmed: {error}"
    ))
}

/// A URL pattern from a script: {exact}, {glob} or {regex:{source,flags}}.
fn pattern_label(pattern: &Value) -> OpResult<String> {
    let invalid = || {
        OpError::not_sent(
            "invalid_argument",
            "waitForURL needs a URL, a glob with * or **, or a RegExp",
        )
    };
    if let Some(exact) = pattern["exact"].as_str() {
        return Ok(format!("{:?}", redact_url(exact)));
    }
    if let Some(glob) = pattern["glob"].as_str().filter(|g| g.len() <= 4096) {
        return Ok(format!("{glob:?}"));
    }
    match (
        pattern["regex"]["source"].as_str(),
        pattern["regex"]["flags"].as_str().unwrap_or_default(),
    ) {
        (Some(source), flags)
            if source.len() <= 4096 && flags.chars().all(|c| "imsu".contains(c)) =>
        {
            Ok(format!("/{source}/{flags}"))
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_has_text_suggests_supported_locators() {
        let message = helper_error("label:has-text('x') is not a valid selector");
        assert!(message.contains("getByText") && message.contains("getByRole"));
        assert_eq!(helper_error("other error"), "other error");
    }

    #[test]
    fn keys_are_named_or_single_characters() {
        assert_eq!(key_spec("Enter").unwrap().3, "\r");
        assert_eq!(key_spec("a").unwrap().1, "KeyA");
        assert_eq!(key_spec("中").unwrap().3, "中");
        assert!(key_spec("Control+A").is_none());
        assert!(key_spec("").is_none());
        assert!(key_spec("\n").is_none());
    }

    #[test]
    fn frames_of_other_sites_add_to_the_sign_in_flags() {
        let mut flags = json!({"password": false, "failed": true, "unreached": 1});
        merge_sign_in(&mut flags, &json!({"unreached": 2}));
        assert_eq!(flags["unreached"], 2);
        merge_sign_in(&mut flags, &json!({"password": true, "unreached": 0}));
        merge_sign_in(&mut flags, &json!({"unreached": 0}));
        assert_eq!(flags["password"], true);
        assert_eq!(flags["failed"], true);
        assert_eq!(flags["unreached"], 0);
        assert_eq!(sign_in_word(&flags, false), "authentication_failed");
    }

    #[test]
    fn sign_in_words_never_claim_success() {
        let w = |flags: Value| sign_in_word(&flags, false);
        assert_eq!(w(json!({"password": true})), "password_required");
        assert_eq!(w(json!({"password": true, "account": true})), "credentials_required");
        assert_eq!(w(json!({"account": true})), "account_required");
        assert_eq!(w(json!({"code": true, "sms": true})), "sms_verification_required");
        assert_eq!(w(json!({"code": true, "email": true})), "email_verification_required");
        assert_eq!(w(json!({"code": true})), "verification_required");
        assert_eq!(w(json!({"code": true, "rejected": true})), "verification_rejected");
        assert_eq!(w(json!({"password": true, "rejected": true})), "credentials_rejected");
        assert_eq!(w(json!({"password": true, "limited": true})), "rate_limited");
        assert_eq!(w(json!({"failed": true})), "authentication_failed");
        assert_eq!(
            w(json!({"failed": true, "browserRejected": true})),
            "browser_rejected"
        );
        assert_eq!(
            w(json!({"limited": true, "browserRejected": true})),
            "rate_limited"
        );
        assert_eq!(
            sign_in_word(&json!({"browserRejected": true}), true),
            "human_verification_required"
        );
        assert_eq!(w(json!({"device": true})), "device_approval_required");
        assert_eq!(w(json!({"unreached": 1})), "unknown");
        assert_eq!(w(json!({"loading": true})), "redirecting");
        assert_eq!(w(json!({})), "sign_in_form_not_detected");
        assert_eq!(sign_in_word(&json!({"password": true}), true), "human_verification_required");
    }

    #[test]
    fn urls_lose_credentials_and_keep_business_parameters() {
        assert_eq!(
            redact_url("https://u:p@example.test/a/b?token=1&page=2#x"),
            "https://example.test/a/b?token=[REDACTED]&page=2#x"
        );
        assert_eq!(
            redact_url("http://127.0.0.1:8080/"),
            "http://127.0.0.1:8080/"
        );
        assert_eq!(redact_url("about:blank"), "about:blank");
        assert_eq!(redact_url("data:text/html,secret"), "data:");
    }
}
