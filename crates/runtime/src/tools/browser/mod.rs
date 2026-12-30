//! The Browser tool: JavaScript in a QuickJS realm that drives a Chrome page
//! over CDP (`browser-use-rs`). There is no other backend.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) mod native;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod frontend;
#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) mod native {
    //! The native Browser is not built for mobile targets.
    pub(crate) fn available() -> bool {
        false
    }
    pub(crate) fn is_selected() -> bool {
        false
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
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct BrowserTarget {
    base: String,
    session: String,
    id: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum BrowserFailure {
    OutcomeUnknown,
    Busy,
    OwnedElsewhere,
}

#[derive(Debug, thiserror::Error, serde::Serialize, serde::Deserialize)]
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
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum OriginCheck {
    Checked,
    /// The page is gone, so no later check of it can succeed either.
    Closed,
    Failed(OriginFailure),
}

/// Fixed messages only: neither the origin nor a CDP error may be returned
/// after a script that could have handled credentials.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error, serde::Serialize, serde::Deserialize)]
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
        Some(BrowserFailure::OwnedElsewhere) => "owned_elsewhere",
        None => "failed",
    };
    json!({"browser_failure":kind,"checked":checked,"message":format!("{error:#}")}).to_string()
}

/// Anything else than a packed failure means that the answer was lost.
pub(crate) fn unpack_failure(text: &str) -> (anyhow::Error, bool) {
    let value: Value = serde_json::from_str(text).unwrap_or_default();
    let kind = match value["browser_failure"].as_str() {
        Some("busy") => Some(BrowserFailure::Busy),
        Some("owned_elsewhere") => Some(BrowserFailure::OwnedElsewhere),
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

/// A task ID as the model may send it: a positive number or its decimal text.
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
pub(super) fn task_number(v: &Value) -> Result<i64> {
    v.as_i64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|n| *n > 0)
        .context("Expected a positive numeric Browser task ID")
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
