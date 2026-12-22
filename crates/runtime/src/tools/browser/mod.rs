//! Permission-gated dsb scripts, scoped to a single session and endpoint.
mod binding;
mod http;
mod output;
mod save;
#[cfg(test)]
pub(crate) mod tests;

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
        parts.push("a CAPTCHA is shown".to_owned());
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
    ToolDefinition {
        name: "Browser".into(),
        summary: Some("Run dsb JavaScript directly (like dsb -e); automatically start the local backend and reuse or open a visible page".into()),
        description: r#"Run JavaScript on the dsb server, like dsb -e. Pass code directly, not a file or method/steps. Use page, context, expect and browserUse. Example: await page.goto(browserUse.args.url); return {title: await page.title(), url: await page.evaluate(() => location.href)};
dsb exposes a subset of Playwright. For live members use `return browserUse.help("playwright")` with ensure_page:false. page.on/once/off events: console, request, response, dialog, download (not pageerror); listeners last one script.
Take page screenshots here too: return await page.screenshot({path:"name.png"}) saves the file and returns an object whose path field Read can open; only what is outside the page, such as a phone's status bar or a native dialog, needs another tool.
The tool waits for the local backend and ensures a visible page if the task is missing, in the browser that is already open when there is one. No Bash health check, log read, start or binding probe needed. Omit task_id to reuse the session binding. If unbound, send page code directly; the first call allocates and binds a task. Use one controller at a time. Set ensure_page:false for attach, close or help. For a specific profile or X display, or to change it, send await browserUse.close({}); await browserUse.start({profile, display}); first, without stopping the service or using another port; browserUse.listProfiles() lists the names. dsb in this session's shell uses the same task; prefer this tool, since only its args take Vault references.
Each call costs a model turn, so put every step you can predict into one script. First return all the controls you need (role, name, checked). Then fill, select and continue in a single script with getByRole/getByLabel locators, expect between pages and a check of the result at the end. Split only where you must decide: a CAPTCHA, an unknown dialog, or before an irreversible submit. A sign-in can be one script up to the point where it needs a code. When the user sends a one-time code, enter it right away through args. Element indexes go stale when the page changes. Return only the fields you need instead of truncating page dumps.
Verify business results. Never replay uncertain actions or shut down the shared service."#.into(),
        input_schema: json!({"type":"object","additionalProperties":false,"required":["code"],"properties":{
            "description":{"type":"string","description":format!("{} The label and code are visible; never include secrets in either.", super::SCRIPT_LABEL_DESCRIPTION)},
            "code":{"type":"string","minLength":1,"description":"Async JavaScript body, up to 1 MiB. To save a newly issued credential on a bound HTTPS page use exactly browserUse.saveToVault() with only args {origin,selector,name,field} and optional description. See dc-vault. Never return secrets."},
            "args":{"type":"object","description":"Values accessible via browserUse.args. On an authorized local foreground turn, put vault://name/field only in args string values, never in keys or code. Vault calls return only the status, what the sign-in page asks for next and, on failure, the failed line and step; do not log, capture or return secrets."},
            "state":{"type":"boolean","description":"Return the final page state. Set it on a script that clicks, fills or navigates, so no second call is needed to see the result."},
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
    let current = backend
        .cloned()
        .map_or_else(Backend::discover, Ok)
        .and_then(|b| Ok(binding::saved(root, session, &b, None)?.or(b.host_task)));
    match current {
        Ok(Some(id)) => bound(id),
        Ok(None) => UNBOUND.into(),
        Err(e) => format!("Task binding unavailable: {e}"),
    }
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
    ) -> bool {
        let matches = || {
            target.session == session
                && target.base == self.base
                && binding::saved(root, session, self, Some(target.id)).ok().flatten()
                    == Some(target.id)
        };
        if !matches() {
            return false;
        }
        let params = json!({"code":ORIGIN_CHECK,"args":{},"state":false,
            "timeoutMs":5000,"sensitive":true});
        let timeout = self.timeout.min(Duration::from_secs(7));
        let Ok(reply) = self.command(target.id, "run_script", params, timeout).await else {
            return false;
        };
        // An opaque origin is serialized as the string "null", never JSON null.
        matches()
            && reply["ok"] == true
            && reply["data"]["result"].as_str().is_some_and(|origin| {
                origin == "null"
                    || reqwest::Url::parse(origin).is_ok_and(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.origin().ascii_serialization() == origin
                    })
            })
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

    pub(crate) async fn execute(
        &self,
        root: &Path,
        session: &str,
        input: &Value,
    ) -> Result<String> {
        // Startup or transport can fail after an ID was reserved. Report the
        // saved binding even then, without retrying an uncertain action.
        let mut sent_to = None;
        let result = self.run(root, session, input, &mut sent_to).await;
        result.map_err(|error| {
            let hint = binding_hint(root, session, Some(self));
            let mut error = if error.to_string().contains(&hint) {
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
    ) -> Result<String> {
        let obj = input.as_object().context("Expected Browser input object")?;
        ensure!(
            obj.keys().all(|key| matches!(
                key.as_str(),
                "code"
                    | "description"
                    | "args"
                    | "state"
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
        if code.trim() == "browserUse.saveToVault()" {
            ensure!(
                obj.keys()
                    .all(|k| matches!(k.as_str(), "code" | "args" | "description"))
                    && !has_reference(&args)?,
                "Vault save accepts only origin, selector, name and field in args"
            );
            return self.save_to_vault(root, session, args, sent_to).await;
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
        let state = boolean("state", false)?;
        // Legacy calls may still request dsb diagnostic protection.
        let sensitive = boolean("sensitive", false)?;
        let ms = obj
            .get("timeout_ms")
            .map_or(Some(300_000), Value::as_u64)
            .filter(|ms| (1..=900_000).contains(ms))
            .context("Expected timeout_ms in 1..900000")?;
        let requested = input.get("task_id").map(binding::number).transpose()?;
        let saved = binding::saved(root, session, self, requested)?;
        self.ensure_ready().await?;
        let id = match saved {
            Some(id) => id,
            None => binding::bind(root, session, self, requested)?,
        };
        if ensure_page && !self.task_active(id).await? {
            let started = self
                .command(id, "start", json!({"headless":false}), self.timeout)
                .await?;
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
        let timeout = Duration::from_millis(ms + 5000).min(self.timeout);
        *sent_to = Some(id);
        let (value, kind) = if let Some(vault) = vault {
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
            let look = json!({"code":include_str!("sign_in.js"),"args":{},"state":false,
                "timeoutMs":10_000,"sensitive":true});
            let page = self.command(id, "run_script", look, Duration::from_secs(12)).await;
            match page.ok().as_ref().and_then(sign_in_state) {
                Some(page) => note = format!("{note}\n{page}"),
                None => note.push_str(" Look at the page in a separate call without Vault args."),
            }
            (json!({"ok":ok,"msg":note}), kind)
        } else {
            let mut reply = self.command(id, "run_script", params, timeout).await?;
            let kind = script_failure(&reply);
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
        output::render(root, id, &value).map_err(|e| failure(kind, e.to_string()))
    }
}
