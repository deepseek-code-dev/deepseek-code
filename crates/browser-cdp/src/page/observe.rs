//! Waiting for what a page does next: `page.waitForAny`, `browserUse.observe`
//! and `page.clickAndObserve`. Changes are noticed from DOM mutations, the
//! document's loader and the page's own events; bounded looks fill gaps.

use super::{OpError, OpResult, Spec};
use crate::cdp::Driver;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// Condition types the host watches itself, not the page's helpers.
const HOST_KINDS: &[&str] = &["navigation", "popup", "download", "js-dialog"];
const PAGE_KINDS: &[&str] = &[
    "account",
    "password",
    "verification-code",
    "error",
    "human-verification",
    "dialog",
    "url",
];
const KEYS: &[&str] = &[
    "type", "selector", "role", "name", "text", "label", "placeholder", "testId", "url", "exact", "as",
];

/// A chunk of in-page waiting: long enough to be event driven, short enough
/// to notice navigation, popups and cancellation between chunks.
const CHUNK: Duration = Duration::from_millis(800);

fn invalid(message: impl Into<String>) -> OpError {
    OpError::NotSent {
        reason: "invalid_argument",
        message: message.into(),
    }
}

/// Checks and normalizes waitForAny's conditions.
pub(crate) fn conditions(list: &Value) -> OpResult<Vec<Value>> {
    let items = list
        .as_array()
        .filter(|l| !l.is_empty() && l.len() <= 20)
        .ok_or_else(|| invalid("waitForAny needs a list of 1..20 conditions"))?;
    let mut out = Vec::new();
    for item in items {
        let object = item
            .as_object()
            .ok_or_else(|| invalid("each waitForAny condition is an object"))?;
        for (key, value) in object {
            if !KEYS.contains(&key.as_str()) {
                return Err(invalid(format!("unknown waitForAny field {key}")));
            }
            let fine = match value {
                Value::String(text) => !text.is_empty() && text.len() <= 2048,
                Value::Bool(_) => key == "exact",
                Value::Object(_) => matches!(key.as_str(), "url" | "name" | "text" | "label" | "placeholder"),
                _ => false,
            };
            if !fine {
                return Err(invalid(format!("waitForAny field {key} has an invalid value")));
            }
        }
        if let Some(kind) = item["type"].as_str() {
            if !HOST_KINDS.contains(&kind) && !PAGE_KINDS.contains(&kind) {
                return Err(invalid(format!(
                    "unknown waitForAny type {kind:?}; use one of {}",
                    [PAGE_KINDS, HOST_KINDS].concat().join(", ")
                )));
            }
            if kind == "url" && item["url"].is_null() {
                return Err(invalid("a url condition needs url"));
            }
        } else if ["selector", "role", "text", "label", "placeholder", "testId"]
            .iter()
            .all(|k| item[*k].is_null())
        {
            return Err(invalid("a waitForAny condition needs type, selector, role, text, label, placeholder or testId"));
        }
        if let Some(css) = item["selector"].as_str() {
            Spec::parse(&json!({"selector": css}))?;
        }
        out.push(item.clone());
    }
    Ok(out)
}

/// A URL condition as the page's helpers take it: {exact}, {glob} or {regex}.
fn url_condition(url: &Value) -> OpResult<Value> {
    match url {
        Value::String(text) if text.contains('*') => Ok(json!({"glob": text})),
        Value::String(text) => Ok(json!({"exact": text})),
        Value::Object(map)
            if map.len() == 1
                && (map.contains_key("regex") || map.contains_key("glob") || map.contains_key("exact")) =>
        {
            Ok(url.clone())
        }
        _ => Err(invalid("a url condition takes a string, a glob or a RegExp")),
    }
}

/// How a matched condition is named in the result.
fn label(condition: &Value, index: usize) -> String {
    if let Some(name) = condition["as"].as_str() {
        return name.to_owned();
    }
    if let Some(kind) = condition["type"].as_str() {
        return kind.to_owned();
    }
    for key in ["selector", "role", "text", "label", "placeholder", "testId"] {
        if let Some(value) = condition[key].as_str() {
            let mut text = format!("{key}:{value}");
            if let Some(name) = condition["name"].as_str() {
                text.push_str(&format!(" {name}"));
            }
            return text;
        }
    }
    format!("condition {index}")
}

impl Driver {
    /// One line on what the page shows, for a wait that ran out. Without it
    /// the caller spends another call to look. Empty when it cannot be read.
    pub(crate) async fn page_now(&self) -> String {
        let look = async {
            let world = self.world().await.ok()?;
            let reply = self.helper(&world, None, "pageNow", &[], true).await.ok()?;
            let page = &reply["value"];
            let shows: Vec<String> = page["shows"]
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(|text| format!("{text:?}"))
                .collect();
            Some(format!(
                "The page now: {:?} {}{}",
                page["title"].as_str().unwrap_or_default(),
                self.show_url(page["url"].as_str().unwrap_or_default()),
                if shows.is_empty() { " (no text)".into() } else { format!(", showing {}", shows.join(", ")) },
            ))
        };
        tokio::time::timeout(Duration::from_secs(2), look).await.ok().flatten().unwrap_or_default()
    }

    /// Runs `source` (which polls in the page and returns `{value}` or null)
    /// until it finds something. It only looks, so when the page moves on it
    /// starts again in the new document instead of reporting an unknown effect.
    pub(crate) async fn wait_for_function(
        &self,
        source: &str,
        arg: &Value,
        timeout: Duration,
    ) -> OpResult<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let arg = json!({"arg": arg, "timeout": left.as_millis() as u64});
            match self.evaluate(source, Some(&arg), left + Duration::from_secs(2)).await {
                Ok(found) if !found.is_null() => return Ok(found),
                Ok(_) => {}
                Err(OpError::OutcomeUnknown(_))
                | Err(OpError::Failed { reason: "page_changed", .. }) => {
                    tokio::time::sleep(Duration::from_millis(100)).await
                }
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                return Err(OpError::failed(
                    "timeout",
                    format!(
                        "page.waitForFunction: still false after {} ms. {}",
                        timeout.as_millis(),
                        self.page_now().await
                    ),
                ));
            }
        }
    }

    /// The first of `conds` that holds within `timeout`, checked together.
    pub(crate) async fn wait_for_any(
        &self,
        conds: &[Value],
        all_frames: bool,
        timeout: Duration,
    ) -> OpResult<Value> {
        let deadline = Instant::now() + timeout;
        let loader = self.main_loader().await.unwrap_or_default();
        let url = self.read("location.href").await.ok();
        let popups = self.extras.popups.lock().unwrap().len();
        let dialogs = self.extras.dialogs.lock().unwrap().len();
        let downloads = self.download_count();
        let host = |kind: &str| conds.iter().position(|c| c["type"] == kind);
        let found = |index: usize| {
            Ok(json!({"matched": label(&conds[index], index), "index": index}))
        };
        let mut page_conds = Vec::new();
        for c in conds {
            if c["type"].as_str().is_some_and(|k| HOST_KINDS.contains(&k)) {
                page_conds.push(json!({"type": c["type"]}));
            } else {
                let mut c = c.clone();
                if c["type"] == "url" {
                    c["url"] = url_condition(&c["url"])?;
                }
                page_conds.push(c);
            }
        }
        loop {
            if let Some(i) = host("popup") {
                if self.extras.popups.lock().unwrap().len() > popups {
                    return found(i);
                }
            }
            if let Some(i) = host("js-dialog") {
                if self.extras.dialogs.lock().unwrap().len() > dialogs {
                    return found(i);
                }
            }
            if let Some(i) = host("download") {
                if self.download_count() > downloads {
                    return found(i);
                }
            }
            if let Some(i) = host("navigation") {
                let now = self.main_loader().await.unwrap_or_default();
                let href = self.read("location.href").await.ok();
                if (!now.is_empty() && now != loader) || (href.is_some() && url.is_some() && href != url) {
                    return found(i);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let chunk = left.min(CHUNK);
            let look = async {
                if all_frames {
                    let mut result = self.probe_frames(json!(page_conds), deadline).await?;
                    if let Some(i) = result["index"].as_u64() {
                        result["matched"] = json!(label(&conds[i as usize], i as usize));
                    } else {
                        tokio::time::sleep(
                            deadline
                                .saturating_duration_since(Instant::now())
                                .min(Duration::from_millis(150)),
                        )
                        .await;
                    }
                    return Ok(json!({"value": result}));
                }
                let world = self.world().await?;
                self.helper(
                    &world,
                    None,
                    "anyOf",
                    &[json!(page_conds), json!(chunk.as_millis() as u64)],
                    true,
                )
                .await
            };
            match tokio::time::timeout(chunk + Duration::from_secs(5), look).await {
                Ok(Ok(reply)) => {
                    if all_frames && reply["value"]["index"].is_u64() {
                        return Ok(reply["value"].clone());
                    }
                    if let Some(i) = reply["value"]["matched"].as_u64() {
                        return found(i as usize);
                    }
                }
                Ok(Err(OpError::Failed { reason: "invalid_selector", message })) => {
                    return Err(OpError::NotSent {
                        reason: "invalid_selector",
                        message,
                    })
                }
                // The document was replaced while waiting: look again (and
                // report a navigation if one was asked for).
                Ok(Err(_)) | Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
            }
            if Instant::now() >= deadline {
                let names: Vec<String> = conds.iter().enumerate().map(|(i, c)| label(c, i)).collect();
                return Err(OpError::failed(
                    "timeout",
                    format!(
                        "none of [{}] happened within {} ms. {}",
                        names.join(", "),
                        timeout.as_millis(),
                        self.page_now().await
                    ),
                ));
            }
        }
    }

    /// Waits until the page differs from the last snapshot (or, with
    /// `until: 'stable'`, also stops changing), then returns what changed.
    /// Without a snapshot to compare with, returns the whole page.
    pub(crate) async fn observe(&self, options: &Value, timeout: Duration) -> OpResult<Value> {
        let until = options["until"].as_str().unwrap_or("changed");
        if !matches!(until, "changed" | "stable") {
            return Err(invalid("observe until must be 'changed' or 'stable'"));
        }
        let base = self.extras.baseline.lock().unwrap().clone();
        let Some(base) = base.filter(|b| b.target == self.target_id()) else {
            return self.snapshot(&json!({}), timeout).await;
        };
        let deadline = Instant::now() + timeout;
        let changed = self.wait_change(&base.sig, &base.loader, deadline).await;
        if changed || until == "stable" {
            self.settle(deadline).await;
        }
        let left = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_secs(5));
        self.snapshot(&json!({"mode": "diff"}), left).await
    }

    /// Takes the base snapshot, clicks once, then observes. The base is
    /// taken before the click, so a fast change is not missed.
    pub(crate) async fn click_and_observe(
        &self,
        selector: &Spec,
        nth: Option<i64>,
        options: &Value,
        timeout: Duration,
    ) -> OpResult<Value> {
        self.snapshot(&json!({}), Duration::from_secs(10)).await?;
        let clicked = self.click(selector, nth, timeout.min(super::ACTION_TIMEOUT)).await?;
        let mut observe = Duration::from_millis(options["observeTimeout"].as_u64().unwrap_or(5000).min(60_000));
        // A submission the browser's form check stopped changes nothing on
        // the page; say so instead of waiting for a change.
        tokio::time::sleep(Duration::from_millis(120)).await;
        let blocked = match self.world().await {
            Ok(world) => self
                .helper(&world, None, "formBlocked", &[], true)
                .await
                .ok()
                .map(|v| v["value"].clone())
                .filter(Value::is_object),
            Err(_) => None,
        };
        if blocked.is_some() {
            observe = Duration::from_millis(300);
        }
        let prefix = match &blocked {
            Some(b) => format!(
                "Clicked. The browser's form check stopped the submission: \"{}\": {}",
                b["name"].as_str().unwrap_or_default(),
                b["message"].as_str().unwrap_or_default()
            ),
            None => "Clicked.".to_owned(),
        };
        match self.observe(&json!({"until": options["until"]}), observe).await {
            Ok(Value::String(text)) => Ok(Value::String(format!("{prefix}\n{text}"))),
            Ok(other) => Ok(other),
            // The click happened; only the look afterwards failed.
            Err(error) => Ok(json!({
                "clicked": clicked,
                "observed": false,
                "note": format!("the click was done; looking at the result failed ({}); check the page before doing anything again", error.reason()),
            })),
        }
    }

    /// True once the page's fingerprint or document differs from `sig`.
    async fn wait_change(&self, sig: &str, loader: &str, deadline: Instant) -> bool {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let now = self.main_loader().await.unwrap_or_default();
            if !now.is_empty() && now != loader {
                return true;
            }
            let chunk = left.min(CHUNK);
            let look = async {
                let world = self.world().await?;
                self.helper(&world, None, "changeFrom", &[json!(sig), json!(chunk.as_millis() as u64)], true)
                    .await
            };
            match tokio::time::timeout(chunk + Duration::from_secs(5), look).await {
                Ok(Ok(reply)) if reply["value"]["changed"] == true => return true,
                Ok(Ok(_)) => {}
                // Replaced while looking: that is a change.
                Ok(Err(_)) | Err(_) => return true,
            }
        }
    }

    /// Waits (at most 2 s, within `deadline`) until the document has loaded
    /// and the fingerprint holds still for 300 ms.
    async fn settle(&self, deadline: Instant) {
        let until = (Instant::now() + Duration::from_secs(2)).min(deadline);
        let mut last = String::new();
        let mut since = Instant::now();
        while Instant::now() < until {
            let ready = self.read("document.readyState").await.ok();
            let sig = self.signature().await.unwrap_or_default();
            if sig != last {
                last = sig;
                since = Instant::now();
            } else if ready.as_ref().and_then(Value::as_str) == Some("complete")
                && since.elapsed() >= Duration::from_millis(300)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_are_checked_before_anything_waits() {
        let ok = conditions(&json!([
            {"type": "password"},
            {"role": "button", "name": "Continue"},
            {"type": "url", "url": "https://example.test/*"},
            {"text": {"regex": {"source": "done", "flags": "i"}}, "as": "done"}
        ]))
        .unwrap();
        assert_eq!(ok.len(), 4);
        assert_eq!(label(&ok[1], 1), "role:button Continue");
        assert_eq!(label(&ok[3], 3), "done");
        for bad in [
            json!([]),
            json!([{"type": "teleport"}]),
            json!([{"evaluate": "x"}]),
            json!([{"name": "only a name"}]),
            json!([{"selector": ""}]),
            json!([{"type": "url"}]),
        ] {
            assert!(conditions(&bad).is_err(), "{bad}");
        }
        assert_eq!(url_condition(&json!("https://a.test/**")).unwrap(), json!({"glob": "https://a.test/**"}));
    }
}
