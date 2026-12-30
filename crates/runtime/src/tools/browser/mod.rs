//! The Browser tool: JavaScript in a QuickJS realm that drives a Chrome page
//! over CDP (`browser-use-rs`). There is no other backend.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) mod native;
#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) mod native {
    //! The native Browser is not built for mobile targets.
    pub(crate) fn available() -> bool {
        false
    }
    pub(crate) fn is_selected() -> bool {
        false
    }
    pub(crate) fn binding_hint(_root: &std::path::Path, _session: &str) -> String {
        super::UNBOUND.into()
    }
    pub(crate) fn definition() -> super::super::ToolDefinition {
        super::super::ToolDefinition {
            name: "Browser".into(),
            summary: Some("Not available on this platform".into()),
            description: "The Browser tool is not available on this platform.".into(),
            input_schema: serde_json::json!({"type":"object","properties":{}}),
        }
    }
}
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod output;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod save;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod scenarios;

use super::ToolDefinition;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::Path;

pub(crate) const ORIGIN_CHECK: &str = "return await page.evaluate(() => location.origin)";

/// Pin recovery to the original page, not whatever a later call might open.
#[derive(Clone, Debug)]
pub(crate) struct BrowserTarget {
    base: String,
    session: String,
    id: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BrowserFailure {
    OutcomeUnknown,
    Busy,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
struct BrowserError {
    kind: Option<BrowserFailure>,
    message: String,
    target: Option<BrowserTarget>,
}

/// A backend that can take the fixed look at a page after an uncertain action.
pub(crate) trait CheckOrigin {
    fn check_origin<'a>(
        &'a self,
        root: &'a Path,
        session: &'a str,
        target: &'a BrowserTarget,
        explicit: bool,
    ) -> impl std::future::Future<Output = OriginCheck> + Send + 'a;
}

/// What the fixed look at a page after an uncertain action found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OriginCheck {
    Checked,
    /// The page is gone, so no later check of it can succeed either.
    Closed,
    Failed(OriginFailure),
}

/// Fixed messages only: neither the origin nor a CDP error may be returned
/// after a script that could have handled credentials.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum OriginFailure {
    #[error("The saved Browser binding does not match the original task")]
    Binding,
    #[error("The original Browser session is busy")]
    Busy,
    #[error("The page did not answer the origin read within {0} seconds; its renderer may still be busy")]
    Timeout(u64),
    #[error("The page returned no readable origin; its document may be changing")]
    Unavailable,
    #[error("The page returned an unsupported origin format")]
    Invalid,
}

pub(crate) fn unknown_target(error: &anyhow::Error) -> Option<&BrowserTarget> {
    error.downcast_ref::<BrowserError>()?.target.as_ref()
}

pub(crate) fn classify_failure(error: &anyhow::Error) -> Option<BrowserFailure> {
    error.downcast_ref::<BrowserError>()?.kind
}

fn failure(kind: Option<BrowserFailure>, message: impl Into<String>) -> anyhow::Error {
    BrowserError {
        kind,
        message: message.into(),
        target: None,
    }
    .into()
}

/// Carries the ID of the user's last message to the browser of a remote host.
pub(crate) const TYPED_MESSAGE: &str = "__typed_message";
tokio::task_local! {
    pub(crate) static HOST_TYPED_MESSAGE: Option<String>;
}

/// A failure as text for the other computer. `checked` says that the page was
/// looked at after an uncertain action.
pub(crate) fn pack_failure(error: &anyhow::Error, checked: bool) -> String {
    let kind = match classify_failure(error) {
        Some(BrowserFailure::OutcomeUnknown) => "outcome_unknown",
        Some(BrowserFailure::Busy) => "busy",
        None => "failed",
    };
    json!({"browser_failure":kind,"checked":checked,"message":format!("{error:#}")}).to_string()
}

/// Anything else than a packed failure means that the answer was lost.
pub(crate) fn unpack_failure(text: &str) -> (anyhow::Error, bool) {
    let value: Value = serde_json::from_str(text).unwrap_or_default();
    let kind = match value["browser_failure"].as_str() {
        Some("busy") => Some(BrowserFailure::Busy),
        Some("failed") => None,
        _ => Some(BrowserFailure::OutcomeUnknown),
    };
    let message = value["message"].as_str().unwrap_or(text);
    (failure(kind, message), value["checked"] == true)
}

/// Credentials and sign-in links never leave the user's computer.
pub(crate) fn needs_this_computer(input: &Value) -> bool {
    let code = input["code"].as_str().unwrap_or_default();
    code.contains("vault://")
        || code.contains("saveToVault")
        || code.contains("openLoginLink")
        || !has_reference(&input["args"]).is_ok_and(|found| !found)
}

pub(crate) fn definition() -> ToolDefinition {
    native::definition()
}

/// Whether a script asks for a separate start call, which this Browser does
/// not have: it opens its page itself.
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
fn starts_task(code: &str) -> bool {
    static START: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\bbrowserUse\s*\.\s*start\s*\(").unwrap());
    START.is_match(code)
}

pub(crate) const UNBOUND: &str = "Task binding: unbound. Send page code directly; the first call allocates and binds a new task.";

#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
fn bound(id: i64) -> String {
    format!("Task binding: bound (task_id={id}); omit task_id to reuse it. Binding alone does not guarantee an open page.")
}

/// A task ID as the model may send it: a positive number or its decimal text.
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
pub(super) fn task_number(v: &Value) -> Result<i64> {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| *n > 0)
        .context("Expected a positive numeric Browser task ID")
}

pub(crate) fn binding_hint(root: &Path, session: &str) -> String {
    native::binding_hint(root, session)
}

/// Whether the last binding that a model message reports is the one in `hint`.
/// Text of the user or the model does not count.
pub(crate) fn last_binding(row: &Value, hint: &str) -> Option<bool> {
    fn texts<'a>(value: &'a Value, found: &mut Vec<&'a str>) {
        match value {
            Value::String(text) => found.push(text),
            Value::Array(items) => items.iter().for_each(|item| texts(item, found)),
            Value::Object(item) => {
                if let Some(value) = item.get("text").or_else(|| item.get("content")) {
                    texts(value, found);
                }
            }
            _ => {}
        }
    }
    let mut found = Vec::new();
    match row["role"].as_str()? {
        "tool" => texts(&row["content"], &mut found),
        "user" => {
            let blocks = row["content"].as_array().map_or(std::slice::from_ref(&row["content"]), Vec::as_slice);
            for block in blocks {
                let mut inner = Vec::new();
                texts(block, &mut inner);
                if block["type"] != "tool_result" {
                    inner.retain(|text| text.starts_with("<system-reminder>\nBrowser: "));
                }
                found.extend(inner);
            }
        }
        _ => {}
    }
    found
        .iter()
        .rev()
        .find_map(|text| Some(text[text.rfind("Task binding: ")?..].starts_with(hint)))
}

fn has_reference(value: &Value) -> Result<bool> {
    let mut found = false;
    match value {
        Value::String(text) => found = text.contains("vault://"),
        Value::Array(items) => {
            for item in items {
                found |= has_reference(item)?;
            }
        }
        Value::Object(obj) => {
            for (key, item) in obj {
                ensure!(
                    !key.contains("vault://"),
                    "Vault references are not allowed in Browser args keys"
                );
                found |= has_reference(item)?;
            }
        }
        _ => {}
    }
    Ok(found)
}

#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
fn expand_args(value: &mut Value, vault: &deepseek_code_vault::References) -> Result<()> {
    match value {
        Value::String(text) => *text = vault.expand(text)?,
        Value::Array(items) => items.iter_mut().try_for_each(|v| expand_args(v, vault))?,
        Value::Object(obj) => obj.values_mut().try_for_each(|v| expand_args(v, vault))?,
        _ => {}
    }
    Ok(())
}
