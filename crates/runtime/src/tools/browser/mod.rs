//! Permission-gated dsb scripts, scoped to a single session and endpoint.
mod binding;
mod handoff;
mod http;
mod images;
mod login;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) mod native;
#[cfg(any(target_os = "android", target_os = "ios"))]
pub(crate) mod native {
    //! The native Browser is not built for mobile targets.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum Kind {
        Dsb,
        Native,
    }
    pub(crate) fn selected() -> anyhow::Result<Kind> {
        match std::env::var("DEEPSEEK_CODE_BROWSER_BACKEND").ok().as_deref().map(str::trim) {
            None | Some("") | Some("dsb") => Ok(Kind::Dsb),
            _ => anyhow::bail!("The native Browser is not available on this platform; no script sent"),
        }
    }
    pub(crate) fn is_selected() -> bool {
        false
    }
}
mod output;
mod save;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod scenarios;

use super::ToolDefinition;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

pub(crate) use http::Backend;

pub(crate) const ORIGIN_CHECK: &str = "return await page.evaluate(() => location.origin)";

/// Pin recovery to the original POST, not whatever a later discovery might bind.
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
    ) -> impl std::future::Future<Output = OriginCheck> + Send + 'a;
}

impl CheckOrigin for Backend {
    fn check_origin<'a>(
        &'a self,
        root: &'a Path,
        session: &'a str,
        target: &'a BrowserTarget,
    ) -> impl std::future::Future<Output = OriginCheck> + Send + 'a {
        Backend::check_origin(self, root, session, target)
    }
}

/// What the fixed look at a page after an uncertain action found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OriginCheck {
    Checked,
    /// The page is gone, so no later check of it can succeed either.
    Closed,
    Failed,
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

// Only inspect dsb's command metadata, never script output, diagnostics or page state.
fn script_failure(reply: &Value) -> Option<BrowserFailure> {
    match reply["ok"].as_bool() {
        Some(true) => return None,
        None => return Some(BrowserFailure::OutcomeUnknown),
        Some(false) => {}
    }
    let data = &reply["data"];
    let steps = [data, &data["failedStep"]];
    if steps.iter().any(|step| {
        step["actionStatus"] == "unknown" || step["execution"]["actionStatus"] == "unknown"
    }) {
        return Some(BrowserFailure::OutcomeUnknown);
    }
    steps
        .iter()
        .any(|step| step["errorCode"] == "COMMAND_BUSY")
        .then_some(BrowserFailure::Busy)
}

/// Why a script with Vault values failed, from facts that cannot carry a value:
/// fixed words, a line inside the script, and names the script itself spells
/// out. The message, frame, logs and page state stay withheld.
fn withheld_failure(reply: &Value, code: &str) -> String {
    let data = &reply["data"];
    let cause = &data["cause"];
    let step = &data["failedStep"];
    let spelled = |name: &&str| {
        !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
            && code.contains(*name)
    };
    let kind = cause["type"].as_str().filter(|kind| {
        matches!(*kind, "SyntaxError" | "ReferenceError" | "TypeError" | "RangeError")
    });
    let line = cause["line"].as_u64().filter(|line| (1..=code.split('\n').count() as u64).contains(line));
    let method = step["method"].as_str().and_then(|method| method.rsplit('.').next()).filter(spelled);
    let reason = match step["reason"].as_str() {
        Some("several_matches") => Some("the locator matches several elements"),
        Some("not_found") => Some("no matching element appeared in time; the page may already have moved on"),
        Some("page_changed") => Some("the page closed or navigated during the call"),
        Some("covered") => Some("another element covers the target"),
        Some("expectation_not_met") => Some("the expected state was not reached"),
        Some("timeout") => Some("timed out"),
        _ => None,
    };
    let mut parts = Vec::new();
    if let Some(line) = line {
        parts.push(format!("line {line}"));
    }
    if let Some(method) = method {
        parts.push(format!("in {method}()"));
    }
    if let Some(name) = cause["missing"].as_str().filter(spelled) {
        parts.push(format!("{name} is not defined in scripts"));
    } else if let Some(name) = cause["property"].as_str().filter(spelled) {
        parts.push(format!("the value before .{name} is undefined or null"));
    } else if let Some(reason) = reason {
        parts.push(reason.to_owned());
    } else if let Some(kind) = kind {
        parts.push(kind.to_owned());
    }
    let place = if parts.is_empty() { String::new() } else { format!("Failed: {}\n", parts.join(", ")) };
    format!("{place}The message is withheld because args used the Vault. Check the page before any retry.")
}

/// One fixed sentence for the flags of `sign_in.js`. Anything else in the reply
/// is dropped: the page and the caller's script both influence it.
fn sign_in_state(reply: &Value) -> Option<String> {
    let flags = reply["data"]["result"].as_object().filter(|_| reply["ok"] == true)?;
    let on = |key: &str| flags.get(key).and_then(Value::as_bool);
    let shown = |key| on(key) == Some(true);
    on("password")?;
    let mut parts = Vec::new();
    if shown("rejected") {
        parts.push("an error says the account, password or code was not accepted".to_owned());
    }
    if shown("limited") {
        parts.push("the site says to wait before trying again".to_owned());
    }
    if shown("captcha") {
        parts.push(format!(
            "a CAPTCHA is shown. {} Resume by checking the page, not by resubmitting",
            handoff::PAUSED
        ));
    }
    if shown("code") {
        let from: Vec<_> = [("email", "email"), ("phone", "phone"), ("app", "an authenticator app")]
            .into_iter()
            .filter_map(|(key, name)| shown(key).then_some(name))
            .collect();
        parts.push(if from.is_empty() {
            "it asks for a verification code".to_owned()
        } else {
            format!("it asks for a verification code (the page mentions {})", from.join(" and "))
        });
    }
    match (shown("account"), shown("password")) {
        (true, true) => parts.push("account and password fields are shown".to_owned()),
        (true, false) => parts.push("an account field is shown".to_owned()),
        (false, true) => parts.push("a password field is shown".to_owned()),
        (false, false) if parts.is_empty() => {
            parts.push("no sign-in field is left; confirm the signed-in account".to_owned());
        }
        _ => {}
    }
    Some(format!("Page now: {}.", parts.join("; ")))
}

pub(crate) fn definition() -> ToolDefinition {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if native::is_selected() {
        return native::definition();
    }
    ToolDefinition {
        name: "Browser".into(),
        summary: Some("Run dsb JavaScript directly (like dsb -e); automatically start the local backend and reuse or open a visible page".into()),
        description: r#"Run JavaScript on the dsb server, like dsb -e. Pass code directly, not a file or method/steps. Use page, context, expect and browserUse. Example: await page.goto(browserUse.args.url); return {title: await page.title(), url: await page.evaluate(() => location.href)};
dsb exposes a subset of Playwright. For live members use `return browserUse.help("playwright")` with ensure_page:false. page.on/once/off events: console, request, response, dialog, download (not pageerror); listeners last one script.
For page screenshots use attach_images:true and return await page.screenshot(). For a deliverable use {path:"shots/view.png",temporary:false}; paths must be relative .png files under the task, no .. or links. Read the returned path only if no image was attached.
Send page code directly. Omit task_id to reuse the binding; the tool starts a visible page if missing. No Bash probe needed. Use one controller. Use profile for a named profile; browserUse.listProfiles() lists names. A binding need not be active: never close before initial start. For a custom display on an inactive task use await browserUse.start({profile,display}). Set ensure_page:false for attach, close or help. Never close another task. Shell dsb shares the binding; only Browser args take Vault references.
For an authorized external WebView use ensure_page:false and browserUse.targets({endpoint}) to select the exact targetId. In a separate call return await browserUse.attach({endpoint,targetId,replace:true}) to switch your external binding. Verify location via page.evaluate in the next call. Do not start a second raw CDP client or print form values.
Group predictable steps, prefer precise getByRole/getByLabel locators and condition waits over sleeps. Check the result; indexes go stale after navigation. Return only needed fields. Pause for unexpected dialogs or irreversible submits. For a CAPTCHA leave the page open, ask the user to complete it, then recheck state without replaying. For an authorized protected login link use exactly browserUse.openLoginLink() with only args {origin,ref} on the matching sign-in page. Never log a link or code.
Verify business results. Never replay uncertain actions or shut down the shared service."#.into(),
        input_schema: json!({"type":"object","additionalProperties":false,"required":["code"],"properties":{
            "description":{"type":"string","description":format!("{} The label and code are visible; never include secrets in either.", super::SCRIPT_LABEL_DESCRIPTION)},
            "code":{"type":"string","minLength":1,"description":"Async JavaScript body, up to 1 MiB. To save a newly issued credential on a bound HTTPS page use exactly browserUse.saveToVault() with only args {origin,selector,name,field} and optional description. See dc-vault. Never return secrets."},
            "args":{"type":"object","description":"Values accessible via browserUse.args. On an authorized local foreground turn, put vault://name/field only in args string values, never in keys or code. Vault calls return only the status, what the sign-in page asks for next and, on failure, the failed line and step; do not log, capture or return secrets."},
            "state":{"type":"boolean","description":"Return the final page state. Set it on a script that clicks, fills or navigates, so no second call is needed to see the result."},
            "profile":{"type":"string","minLength":1,"description":"Start this named profile if absent, or require it on the active task. Never switches or closes an existing page."},
            "attach_images":{"type":"boolean","description":"Attach up to two screenshots (PNG/JPEG, 4 MiB each) from this successful script. Use await page.screenshot() in code. Screenshots are temporary unless temporary:false is set on the screenshot. Off by default; unavailable for sensitive or Vault calls."},
            "timeout_ms":{"type":"integer","minimum":1,"maximum":900000,"description":"Server script timeout; default 300000."},
            "ensure_page":{"type":"boolean","description":"Open a visible page only if absent. Default true, or false when the code calls browserUse.start."},
            "task_id":{"description":"Only for initial handoff of an owned task. Use a decimal string for long IDs.","anyOf":[{"type":"string"},{"type":"integer"}]}
        }}),
    }
}

/// Whether a script starts its task itself. A task opened for it first would
/// make that start fail, since a running task cannot be started again.
fn starts_task(code: &str) -> bool {
    static START: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\bbrowserUse\s*\.\s*start\s*\(").unwrap());
    START.is_match(code)
}

const TASK_ENV: &str = "DSB_TASK_ID";
/// Marks a `DSB_TASK_ID` as set for a session's shell, so a dcl started there
/// does not take it for its own host binding.
const SHELL_TASK_ENV: &str = "DCL_SHELL_DSB_TASK_ID";

fn host_task(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    get(TASK_ENV).filter(|task| get(SHELL_TASK_ENV).as_ref() != Some(task))
}

/// Variables that make `dsb` in a session's shell use the same task as the
/// Browser tool. Empty when the host bound a task itself.
pub(crate) fn shell_env(root: &Path, session: &str) -> Vec<(&'static str, String)> {
    // A native page has no dsb task, so a shell `dsb` must not be pointed at one.
    if native::is_selected() {
        return Vec::new();
    }
    let get = |key: &str| std::env::var(key).ok().filter(|value| !value.is_empty());
    if host_task(get).is_some() {
        return Vec::new();
    }
    let task = binding::shell_task(root, session).to_string();
    vec![(TASK_ENV, task.clone()), (SHELL_TASK_ENV, task)]
}

pub(crate) const UNBOUND: &str = "Task binding: unbound. Send page code directly; the first call allocates and binds a new task.";

fn bound(id: i64) -> String {
    format!("Task binding: bound (task_id={id}); omit task_id to reuse it. Binding alone does not guarantee an open page.")
}

pub(crate) fn binding_hint(root: &Path, session: &str, backend: Option<&Backend>) -> String {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if native::is_selected() {
        return native::binding_hint(root, session);
    }
    let current = backend
        .cloned()
        .map_or_else(Backend::discover, Ok)
        .and_then(|b| {
            Ok(match binding::load(root, session, &b, None)? {
                Some(task) if task.waiting_since.is_some() => {
                    Some(format!("{}\n{}", bound(task.id), handoff::PAUSED))
                }
                Some(task) => Some(bound(task.id)),
                None => b.host_task.map(bound),
            })
        });
    match current {
        Ok(Some(hint)) => hint,
        Ok(None) => UNBOUND.into(),
        Err(e) => format!("Task binding unavailable: {e}"),
    }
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
    found.iter().rev().find_map(|text| {
        let rest = text[text.rfind("Task binding: ")?..].strip_prefix(hint);
        Some(rest.is_some_and(|rest| !rest.trim_start().starts_with(handoff::PAUSED)))
    })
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

fn expand_args(value: &mut Value, vault: &deepseek_code_vault::References) -> Result<()> {
    match value {
        Value::String(text) => *text = vault.expand(text)?,
        Value::Array(items) => items.iter_mut().try_for_each(|v| expand_args(v, vault))?,
        Value::Object(obj) => obj.values_mut().try_for_each(|v| expand_args(v, vault))?,
        _ => {}
    }
    Ok(())
}

impl Backend {
    /// Never start a service, allocate a task, open a page, or render page data.
    pub(crate) async fn check_origin(
        &self,
        root: &Path,
        session: &str,
        target: &BrowserTarget,
    ) -> OriginCheck {
        let matches = || {
            target.session == session
                && target.base == self.base
                && binding::saved(root, session, self, Some(target.id)).ok().flatten()
                    == Some(target.id)
        };
        if !matches() {
            return OriginCheck::Failed;
        }
        let params = json!({"code":ORIGIN_CHECK,"args":{},"state":false,
            "timeoutMs":5000,"sensitive":true});
        let timeout = self.timeout.min(Duration::from_secs(7));
        let Ok(reply) = self.command(target.id, "run_script", params, timeout).await else {
            return OriginCheck::Failed;
        };
        if !matches() {
            return OriginCheck::Failed;
        }
        // Fixed texts of dsb and Playwright. The message itself is not passed on.
        if reply["ok"] == false
            && reply["msg"].as_str().is_some_and(|text| {
                text.starts_with("Target page, context or browser has been closed")
                    || text.starts_with("No page for this task")
            })
        {
            return OriginCheck::Closed;
        }
        // An opaque origin is serialized as the string "null", never JSON null.
        let checked = reply["ok"] == true
            && reply["data"]["result"].as_str().is_some_and(|origin| {
                origin == "null"
                    || reqwest::Url::parse(origin).is_ok_and(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.origin().ascii_serialization() == origin
                    })
            });
        if checked { OriginCheck::Checked } else { OriginCheck::Failed }
    }

    fn vault_access(&self) -> Result<deepseek_code_vault::References> {
        ensure!(
            matches!(
                reqwest::Url::parse(&self.base)?.host_str(),
                Some("localhost" | "127.0.0.1" | "[::1]")
            ),
            "Browser Vault references require a local dsb endpoint"
        );
        crate::tools::vault::current()
            .context("Browser Vault references require an authorized local foreground turn")
    }

    #[cfg(test)]
    pub(crate) async fn execute(
        &self,
        root: &Path,
        session: &str,
        input: &Value,
    ) -> Result<String> {
        match self.execute_with_images(root, session, input).await? {
            Value::String(text) => Ok(text),
            _ => anyhow::bail!("Expected a text-only Browser result"),
        }
    }

    pub(crate) async fn execute_with_images(
        &self,
        root: &Path,
        session: &str,
        input: &Value,
    ) -> Result<Value> {
        // Startup or transport can fail after an ID was reserved. Report the
        // saved binding even then, without retrying an uncertain action.
        let mut sent_to = None;
        let result = self.run(root, session, input, &mut sent_to).await;
        result.map_err(|error| {
            let hint = binding_hint(root, session, Some(self));
            let message = error.to_string();
            let hint = if message.contains(handoff::PAUSED) {
                hint.trim_end_matches(handoff::PAUSED).trim_end()
            } else {
                &hint
            };
            let mut error = if message.contains(hint) {
                error
            } else {
                failure(classify_failure(&error), format!("{hint}\n{error:#}"))
            };
            if let Some(error) = error.downcast_mut::<BrowserError>() {
                if error.kind == Some(BrowserFailure::OutcomeUnknown) {
                    error.target = sent_to.map(|id| BrowserTarget {
                        base: self.base.clone(),
                        session: session.to_owned(),
                        id,
                    });
                }
            }
            error
        })
    }

    async fn run(
        &self,
        root: &Path,
        session: &str,
        input: &Value,
        sent_to: &mut Option<i64>,
    ) -> Result<Value> {
        let requested = input.get("task_id").map(binding::number).transpose()?;
        let saved = binding::load(root, session, self, requested)?;
        if let Some(status) = Box::pin(self.handoff(root, session, input, saved.as_ref())).await? {
            return Ok(Value::String(status));
        }
        let obj = input.as_object().context("Expected Browser input object")?;
        ensure!(
            obj.keys().all(|key| matches!(
                key.as_str(),
                "code"
                    | "description"
                    | "args"
                    | "state"
                    | "profile"
                    | "attach_images"
                    | "timeout_ms"
                    | "task_id"
                    | "ensure_page"
                    | "sensitive"
            )),
            "Browser expects JavaScript in code, not method/steps or a file"
        );
        let code = input["code"]
            .as_str()
            .context("Expected JavaScript in code")?;
        ensure!(
            !code.trim().is_empty() && code.len() <= 1 << 20,
            "Expected nonempty code of at most 1 MiB"
        );
        ensure!(
            !code.contains("vault://"),
            "Put Vault references in Browser args values, not code"
        );
        let args = obj.get("args").cloned().unwrap_or_else(|| json!({}));
        ensure!(args.is_object(), "Browser args must be an object");
        let save = deepseek_code_vault::is_browser_save(code);
        ensure!(
            save || !code.contains("browserUse.saveToVault("),
            "browserUse.saveToVault() must be the whole script, with origin, selector, name and field in args. No script sent."
        );
        if save {
            ensure!(
                obj.keys()
                    .all(|k| matches!(k.as_str(), "code" | "args" | "description"))
                    && !has_reference(&args)?,
                "Vault save accepts only origin, selector, name and field in args"
            );
            return self
                .save_to_vault(root, session, args, sent_to)
                .await
                .map(Value::String);
        }
        let vault = if has_reference(&args)? {
            Some(self.vault_access()?)
        } else {
            None
        };
        let boolean = |key: &str, default| {
            obj.get(key).map_or(Ok(default), |v| {
                v.as_bool()
                    .with_context(|| format!("Expected boolean {key}"))
            })
        };
        let ensure_page = boolean("ensure_page", !starts_task(code))?;
        let profile = obj
            .get("profile")
            .map(|v| {
                v.as_str()
                    .filter(|s| {
                        !s.trim().is_empty() && s.len() <= 256 && !s.contains(char::is_control)
                    })
                    .context("Expected a nonempty profile name")
            })
            .transpose()?;
        ensure!(
            profile.is_none() || (ensure_page && !starts_task(code)),
            "Use profile with page code, without browserUse.start or ensure_page:false"
        );
        let state = boolean("state", false)?;
        // Legacy calls may still request dsb diagnostic protection.
        let sensitive = boolean("sensitive", false)?;
        let attach = boolean("attach_images", false)? && !sensitive && vault.is_none();
        let ms = obj
            .get("timeout_ms")
            .map_or(Some(300_000), Value::as_u64)
            .filter(|ms| (1..=900_000).contains(ms))
            .context("Expected timeout_ms in 1..900000")?;
        self.ensure_ready().await?;
        let id = match saved {
            Some(task) => task.id,
            None => binding::bind(root, session, self, requested)?,
        };
        if ensure_page && !self.task_matches(id, profile).await? {
            let mut start = json!({"headless":false});
            if let Some(profile) = profile {
                start["profile"] = json!(profile);
            }
            let started = self.command(id, "start", start, self.timeout).await?;
            if started["ok"] != true {
                return Err(failure(
                    (started["data"]["errorCode"] == "COMMAND_BUSY")
                        .then_some(BrowserFailure::Busy),
                    format!(
                        "Browser task {id} start failed; script not sent: {}",
                        started["msg"]
                    ),
                ));
            }
        }
        let mut params = json!({"code":code,"args":args,"state":state && vault.is_none(),
            "timeoutMs":ms,"sensitive":sensitive || vault.is_some()});
        if attach {
            params["attachImages"] = json!(true);
            params["temporaryScreenshots"] = json!(true);
        }
        let timeout = Duration::from_millis(ms + 5000).min(self.timeout);
        *sent_to = Some(id);
        let (mut value, kind) = if let Some(vault) = vault {
            expand_args(&mut params["args"], &vault)
                .map_err(|e| anyhow::anyhow!("{}", vault.redact(&format!("{e:#}"))))?;
            // Scripts can echo transformed credentials, including screenshots. Never
            // pass their payload, diagnostics or attachments to the spill renderer.
            const UNKNOWN: &str = "Browser Vault script outcome unknown; do not replay";
            let reply = self
                .command(id, "run_script", params, timeout)
                .await
                .map_err(|e| failure(classify_failure(&e), UNKNOWN))?;
            let kind = script_failure(&reply);
            let ok = reply["ok"]
                .as_bool()
                .ok_or_else(|| failure(kind, UNKNOWN))?;
            let mut note = if ok {
                "The result is withheld because args used the Vault.".to_owned()
            } else {
                withheld_failure(&reply, code)
            };
            // Unknown actions get only the executor's fixed origin check.
            if kind == Some(BrowserFailure::OutcomeUnknown) {
                return Err(failure(kind, note));
            }
            // The script has already run, so failing to look never fails the call.
            match Box::pin(self.after_login(root, session, id)).await? {
                Some(page) => note = format!("{note}\n{page}"),
                None => note.push_str(" Look at the page in a separate call without Vault args."),
            }
            (json!({"ok":ok,"msg":note}), kind)
        } else {
            let mut reply = self.command(id, "run_script", params, timeout).await?;
            let kind = script_failure(&reply);
            if output::human_check(&reply["data"]["state"]) {
                binding::set_waiting(root, session, self, id, true).context(
                    "Browser action already dispatched. Cannot save human handoff; do not retry",
                )?;
            }
            // Add advice only to a rejected event registration, not to text in
            // page state, logs, successful results or withheld Vault replies.
            if kind.is_none()
                && reply["ok"] == false
                && reply["msg"] == "Expected console, request, response, dialog or download"
            {
                reply["msg"] = json!("dsb page.on/once/off supports console, request, response, dialog and download, not pageerror. For uncaught errors in the current document, register a window 'error' listener via page.evaluate before the action. For console messages use page.on('console', ...). Check supported members with browserUse.help(\"playwright\").");
            }
            (reply, kind)
        };
        let images = images::take(&mut value, attach);
        let text = output::render(root, id, &value).map_err(|e| failure(kind, e.to_string()))?;
        if images.is_empty() {
            Ok(Value::String(text))
        } else {
            Ok(json!({"content":text,"__browser_images":images}))
        }
    }
}
