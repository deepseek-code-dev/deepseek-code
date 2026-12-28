//! The native Browser backend: QuickJS → Rust → CDP → a Chrome this host owns.
//!
//! Selected only by the trusted host setting `DEEPSEEK_CODE_BROWSER_BACKEND=native`.
//! In this mode nothing here discovers, probes or contacts dsb, Java, Node.js,
//! Python, an MCP browser service or the Desktop Bridge, and a failure never
//! falls back to them. Vault references, login links, human-check handoff,
//! image attachments and named profiles are refused before anything starts.

use super::{bound, failure, BrowserError, BrowserFailure, BrowserTarget, OriginCheck};
use anyhow::{ensure, Context, Result};
use browser_use_rs::script::{self, ScriptFailure};
use browser_use_rs::session::{self, OpenError, Paths};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

/// Trusted host configuration; never a model argument.
pub(crate) const BACKEND_ENV: &str = "DEEPSEEK_CODE_BROWSER_BACKEND";
/// Test-only: run the native Chrome headless. Acceptance runs stay visible.
pub(crate) const HEADLESS_ENV: &str = "DEEPSEEK_CODE_BROWSER_NATIVE_HEADLESS";
/// The `base` of every native recovery target.
const NATIVE_BASE: &str = "native";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    Dsb,
    Native,
}

pub(crate) fn kind_from(value: Option<&str>) -> Result<Kind> {
    match value.map(str::trim) {
        None | Some("") | Some("dsb") => Ok(Kind::Dsb),
        Some("native") => Ok(Kind::Native),
        Some(_) => anyhow::bail!("{BACKEND_ENV} must be \"native\" or \"dsb\"; no script sent"),
    }
}

/// The backend chosen by the host for this process.
pub(crate) fn selected() -> Result<Kind> {
    kind_from(std::env::var(BACKEND_ENV).ok().as_deref())
}

pub(crate) fn is_selected() -> bool {
    matches!(selected(), Ok(Kind::Native))
}

fn paths(root: &Path, session: &str) -> Paths {
    let layout = crate::data_layout::DataLayout::from_root(root);
    Paths::new(
        &layout.state_dir("browser-native"),
        &layout.cache_dir("tool-outputs").join("browser-native"),
        session,
    )
}

/// Whether a native page could be opened here. Bounded and local: it looks
/// for the executable and checks the user; it starts nothing.
pub(crate) fn available() -> bool {
    match browser_use_rs::Endpoint::from_env() {
        // Configured and valid; not contacted here.
        Ok(Some(_)) => true,
        Ok(None) => browser_use_rs::chrome::availability().is_ok(),
        Err(_) => false,
    }
}

pub(crate) fn binding_hint(root: &Path, session: &str) -> String {
    match session::saved_binding(&paths(root, session)) {
        Ok(Some(id)) => bound(id),
        Ok(None) => super::UNBOUND.into(),
        Err(e) => format!("Task binding unavailable: {e}"),
    }
}

pub(crate) fn definition() -> super::super::ToolDefinition {
    super::super::ToolDefinition {
        name: "Browser".into(),
        summary: Some("Run browser JavaScript in a native, sandboxed QuickJS realm that drives a visible Chrome owned by this session".into()),
        description: r#"Run one async JavaScript body against this session's own visible Chrome page (native backend). Pass code directly, not a file or steps. Example: await page.goto(browserUse.args.url); await page.fill('#q', browserUse.args.q); await page.click('#go'); await page.locator('#result').waitFor(); return {title: await page.title(), text: await page.locator('#result').textContent()};
Supported: page.goto(url) (http, https, about:blank), goBack, goForward, reload, title(), url(), content(), page.evaluate(fn, arg) (fn runs in the page and cannot see script variables; pass one JSON arg), locators page.locator(css), getByRole(role, {name}), getByText, getByLabel, getByPlaceholder, getByTestId, getByAltText, getByTitle (chainable, nth(i)/first()/last()), with fill, clear, click, dblclick, hover, press(key), type(text), check, uncheck, selectOption(valueOrLabel), textContent, innerText, getAttribute, inputValue, isVisible, isEnabled, isChecked, count, waitFor({state}), evaluate(fn(el, arg)), screenshot(); page.keyboard.press/type, waitForURL(url|glob|RegExp), waitForLoadState, waitForTimeout, page.screenshot({fullPage}) (returns a saved file path), expect(locator|page) with toBeVisible, toBeHidden, toBeEnabled, toBeDisabled, toBeChecked, toHaveText, toContainText, toHaveValue, toHaveCount, toHaveAttribute, toHaveClass, toHaveURL, toHaveTitle and .not, browserUse.args, browserUse.help(), browserUse.getBrowserState({includeElements:true}) (url, title and visible interactive elements with a unique CSS selector each), browserUse.close({}).
Human verification: goto fails with reason human_verification when the page asks a person to prove they are human. Never try to solve or click it; tell the user, and after they complete it in the visible Chrome window, call browserUse.resumeAfterVerification({timeout}) in a new call (it waits, default 120 s, and sends no input).
If the host configured a CDP endpoint (another browser, possibly on a remote Windows or Linux machine), the page is a new tab there; browserUse.targets() lists that browser's pages and, in a separate call with ensure_page:false, browserUse.attach({targetId}) switches to one (close then only detaches). Addresses are host settings, never script arguments.
Not supported here and they fail: key combinations, clicking by element index, context, page.on, waitForEvent/waitForResponse/routes, popups, iframes, uploads, profiles, attach_images, Vault references, saveToVault, openLoginLink and solving human checks. Use CSS selectors from getBrowserState instead of indexes.
Locators must match exactly one element; actions wait up to 6.5 s (option {timeout}) for it to be visible, enabled and not covered, then send real input. Dialogs are answered by the host (alert accepted, others dismissed) and reported. At most 200 page steps per call. Set state:true to get the final URL and title. ensure_page:false never opens a page.
Check business results. If an outcome is unknown, never replay; inspect the page first. Never close another task."#.into(),
        input_schema: json!({"type":"object","additionalProperties":false,"required":["code"],"properties":{
            "description":{"type":"string","description":format!("{} The label and code are visible; never include secrets in either.", super::super::SCRIPT_LABEL_DESCRIPTION)},
            "code":{"type":"string","minLength":1,"description":"Async JavaScript body, up to 1 MiB."},
            "args":{"type":"object","description":"JSON values available as browserUse.args. No Vault references."},
            "state":{"type":"boolean","description":"Also return the final page URL (without query) and title."},
            "timeout_ms":{"type":"integer","minimum":1,"maximum":900000,"description":"Total time for the script and all its steps; default 300000."},
            "ensure_page":{"type":"boolean","description":"Open a visible page if none is open. Default true; false for help, close or a read-only check."},
            "task_id":{"description":"Only this session's own native task ID.","anyOf":[{"type":"string"},{"type":"integer"}]}
        }}),
    }
}

/// Refusals that need no page, no lock and no Chrome.
fn validate(
    input: &Value,
    nested: bool,
) -> Result<(String, Value, bool, bool, Duration, Option<i64>)> {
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
        !code.trim().is_empty() && code.len() <= script::MAX_SOURCE_BYTES,
        "Expected nonempty code of at most 1 MiB"
    );
    ensure!(
        !nested,
        "The native Browser cannot be used from a ToolScript job: the page belongs to the foreground session. No script sent; call Browser directly"
    );
    let args = obj.get("args").cloned().unwrap_or_else(|| json!({}));
    ensure!(args.is_object(), "Browser args must be an object");
    ensure!(
        !code.contains("vault://") && !super::has_reference(&args)?,
        "The native Browser does not accept Vault references yet; no script sent and no credential was read"
    );
    for (word, what) in [
        ("saveToVault", "browserUse.saveToVault()"),
        ("openLoginLink", "browserUse.openLoginLink()"),
    ] {
        ensure!(
            !code.contains(word),
            "{what} is not available with the native Browser; no script sent"
        );
    }
    ensure!(!super::starts_task(code), "browserUse.start() is a dsb call; the native Browser opens its page itself (ensure_page). No script sent");
    ensure!(
        !obj.contains_key("profile"),
        "Named profiles are not supported by the native Browser; no script sent"
    );
    let flag = |key: &str| {
        obj.get(key).map_or(Ok(None), |v| {
            v.as_bool()
                .map(Some)
                .with_context(|| format!("Expected boolean {key}"))
        })
    };
    ensure!(flag("attach_images")? != Some(true), "attach_images is not supported by the native Browser; return page.screenshot() for a saved file instead. No script sent");
    ensure!(
        flag("sensitive")? != Some(true),
        "sensitive is not supported by the native Browser; no script sent"
    );
    let state = flag("state")?.unwrap_or(false);
    let ensure_page = flag("ensure_page")?.unwrap_or(true);
    let ms = obj
        .get("timeout_ms")
        .map_or(Some(300_000), Value::as_u64)
        .filter(|ms| (1..=900_000).contains(ms))
        .context("Expected timeout_ms in 1..900000")?;
    let requested = input
        .get("task_id")
        .map(super::binding::number)
        .transpose()?;
    Ok((
        code.to_owned(),
        args,
        state,
        ensure_page,
        Duration::from_millis(ms),
        requested,
    ))
}

/// How this host opens a page: a configured CDP endpoint (local or remote)
/// gets a new tab; otherwise a Chrome this host launches.
fn opener() -> Result<session::Opener> {
    if let Some(endpoint) = browser_use_rs::Endpoint::from_env()? {
        return Ok(session::Opener::Attach {
            endpoint,
            timeout: Duration::from_secs(30),
        });
    }
    Ok(session::Opener::Launch(launch_options()?))
}

fn launch_options() -> Result<browser_use_rs::LaunchOptions> {
    let mut options = browser_use_rs::LaunchOptions::discover()?;
    options.headless = std::env::var(HEADLESS_ENV).is_ok_and(|v| v == "1");
    #[cfg(all(unix, not(target_os = "macos")))]
    ensure!(
        options.headless || ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty())),
        "No display is available for a visible native Browser page (DISPLAY or WAYLAND_DISPLAY). No page was opened and no script sent"
    );
    Ok(options)
}

fn unknown(session: &str, id: i64, message: String) -> anyhow::Error {
    BrowserError {
        kind: Some(BrowserFailure::OutcomeUnknown),
        message,
        target: Some(BrowserTarget {
            base: NATIVE_BASE.into(),
            session: session.to_owned(),
            id,
        }),
    }
    .into()
}

pub(crate) async fn execute(
    root: &Path,
    session: &str,
    input: &Value,
    nested: bool,
) -> Result<Value> {
    ensure!(!session.is_empty(), "Browser requires a session");
    let (code, args, state, ensure_page, timeout, requested) = validate(input, nested)?;
    let paths = paths(root, session);
    if let Some(id) = requested {
        ensure!(
            session::saved_binding(&paths)? == Some(id),
            "task_id {id} is not this session's native task. No script sent"
        );
    }
    let controller = match session::open(&paths, session) {
        Ok(controller) => controller,
        Err(OpenError::Busy) => {
            return Err(failure(
                Some(BrowserFailure::Busy),
                OpenError::Busy.to_string(),
            ))
        }
        Err(OpenError::Failed(e)) => {
            return Err(e.context("Cannot open the native Browser session; no script sent"))
        }
    };
    let id = controller.id;
    let Some(_running) = controller.begin() else {
        return Err(failure(
            Some(BrowserFailure::Busy),
            format!(
                "{}\nAnother Browser call of this session is running; no script sent",
                bound(id)
            ),
        ));
    };
    let mut notes = Vec::new();
    if ensure_page {
        let options = opener()?;
        match controller.ensure_page(&options).await {
            Ok(Some(note)) => notes.push(note),
            Ok(None) => {}
            Err(e) => {
                return Err(e.context(format!(
                    "{}\nCould not open a native page; no script sent",
                    bound(id)
                )))
            }
        }
    } else if !controller.has_live_page().await {
        notes.extend(controller.take_lost());
    }
    let outcome = script::run(
        controller.slot.clone(),
        &code,
        args,
        timeout,
        deepseek_code_toolscript::Cancellation::new(),
    )
    .await;
    let (notices, final_state) = {
        let mut slot = controller.slot.lock().await;
        match slot.as_mut() {
            Some(page) => {
                let notices = page.take_notices();
                let final_state = if state && outcome.is_ok() {
                    page.run("getBrowserState", &json!({}), Duration::from_secs(5))
                        .await
                        .ok()
                } else {
                    None
                };
                (notices, final_state)
            }
            None => (Vec::new(), None),
        }
    };
    let mut data = json!({});
    if !notes.is_empty() {
        data["note"] = json!(notes.join(" "));
    }
    if !notices.is_empty() {
        data["notices"] = json!(notices);
    }
    let reply = match outcome {
        Ok(done) => {
            data["result"] = done.result;
            data["steps"] = json!(done.steps);
            if !done.logs.is_empty() {
                data["logs"] = json!(done.logs.lines().collect::<Vec<_>>());
            }
            if let Some(final_state) = final_state {
                data["state"] = final_state;
            }
            if done.closed {
                data["closed"] = json!("The native page and its Chrome were closed");
            }
            json!({"ok": true, "data": data})
        }
        Err(ScriptFailure::NotRun(message)) => {
            return Err(failure(
                None,
                format!("{}\n{message}; no script sent", bound(id)),
            ))
        }
        Err(ScriptFailure::Failed {
            message,
            steps,
            logs,
            failed_step,
        }) => {
            data["steps"] = json!(steps);
            if let Some(step) = failed_step {
                data["failedStep"] = step;
            }
            if !logs.is_empty() {
                data["logs"] = json!(logs.lines().collect::<Vec<_>>());
            }
            json!({"ok": false, "msg": message, "data": data})
        }
        Err(ScriptFailure::OutcomeUnknown {
            message,
            steps,
            logs,
        }) => {
            data["steps"] = json!(steps);
            if !logs.is_empty() {
                data["logs"] = json!(logs.lines().collect::<Vec<_>>());
            }
            let rendered = super::output::render(
                root,
                id,
                &json!({"ok": false, "msg": message, "data": data}),
            );
            let text = match rendered {
                Ok(text) => text,
                Err(error) => error.to_string(),
            };
            return Err(unknown(session, id, text));
        }
    };
    super::output::render(root, id, &reply)
        .map(Value::String)
        .map_err(|e| failure(None, e.to_string()))
}

/// The fixed recovery look: the origin of this session's live native page in
/// this process. Never opens a page, never starts Chrome, never runs model code.
pub(crate) async fn check_origin(
    root: &Path,
    session: &str,
    target: &BrowserTarget,
) -> OriginCheck {
    let paths = paths(root, session);
    if target.base != NATIVE_BASE
        || target.session != session
        || session::saved_binding(&paths).ok().flatten() != Some(target.id)
    {
        return OriginCheck::Failed;
    }
    let Some(controller) = session::current(&paths) else {
        return OriginCheck::Closed;
    };
    let Some(_running) = controller.begin() else {
        return OriginCheck::Failed;
    };
    if !controller.has_live_page().await {
        return OriginCheck::Closed;
    }
    match tokio::time::timeout(Duration::from_secs(7), controller.origin()).await {
        Ok(Some(Some(origin))) => {
            let valid = origin == "null"
                || reqwest::Url::parse(&origin).is_ok_and(|url| {
                    matches!(url.scheme(), "http" | "https")
                        && url.origin().ascii_serialization() == origin
                });
            if valid {
                OriginCheck::Checked
            } else {
                OriginCheck::Failed
            }
        }
        Ok(None) => OriginCheck::Closed,
        _ => OriginCheck::Failed,
    }
}

/// The native backend as a recovery participant.
#[derive(Clone, Copy)]
pub(crate) struct Native;

impl super::CheckOrigin for Native {
    fn check_origin<'a>(
        &'a self,
        root: &'a Path,
        session: &'a str,
        target: &'a BrowserTarget,
    ) -> impl std::future::Future<Output = OriginCheck> + Send + 'a {
        // Type-erased, like the native execute future (see builtins.rs).
        let check: std::pin::Pin<Box<dyn std::future::Future<Output = OriginCheck> + Send + 'a>> =
            Box::pin(check_origin(root, session, target));
        check
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(root: &Path) -> Vec<String> {
        fn walk(dir: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push(path.display().to_string());
                }
            }
        }
        let mut out = Vec::new();
        walk(root, &mut out);
        out
    }

    #[test]
    fn only_native_or_dsb_is_accepted_and_unset_keeps_dsb() {
        assert_eq!(kind_from(None).unwrap(), Kind::Dsb);
        assert_eq!(kind_from(Some("")).unwrap(), Kind::Dsb);
        assert_eq!(kind_from(Some("dsb")).unwrap(), Kind::Dsb);
        assert_eq!(kind_from(Some("native")).unwrap(), Kind::Native);
        for bad in ["Native", "playwright", "node", "auto", "1"] {
            assert!(kind_from(Some(bad)).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn refusals_happen_before_any_lock_binding_or_chrome() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            (
                json!({"code":"return 1","args":{"user":{"pass":"vault://site/password"}}}),
                false,
                "Vault",
            ),
            (json!({"code":"return 'vault://x/y'"}), false, "Vault"),
            (
                json!({"code":"return 1","args":{"vault://k":"v"}}),
                false,
                "Vault",
            ),
            (
                json!({"code":"return await browserUse.saveToVault()","args":{}}),
                false,
                "saveToVault",
            ),
            (
                json!({"code":"return await browserUse.openLoginLink()"}),
                false,
                "openLoginLink",
            ),
            (
                json!({"code":"await browserUse.start({profile:'a'})"}),
                false,
                "dsb call",
            ),
            (
                json!({"code":"return 1","profile":"work"}),
                false,
                "profiles",
            ),
            (
                json!({"code":"return 1","attach_images":true}),
                false,
                "attach_images",
            ),
            (
                json!({"code":"return 1","sensitive":true}),
                false,
                "sensitive",
            ),
            (
                json!({"code":"return 1","timeout_ms":0}),
                false,
                "timeout_ms",
            ),
            (
                json!({"code":"return 1","method":"goto"}),
                false,
                "not method/steps",
            ),
            (json!({"code":"return 1"}), true, "ToolScript job"),
            (
                json!({"code":"return 1","task_id":42}),
                false,
                "not this session's native task",
            ),
        ];
        for (input, nested, expected) in cases {
            let error = execute(dir.path(), "s1", &input, nested).await.unwrap_err();
            assert!(
                format!("{error:#}").contains(expected),
                "{input}: {error:#}"
            );
            assert!(super::super::classify_failure(&error).is_none());
        }
        assert!(
            files(dir.path()).is_empty(),
            "no lock, binding or profile: {:?}",
            files(dir.path())
        );
    }

    #[tokio::test]
    async fn help_and_close_run_without_a_page_and_bind_only_natively() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(binding_hint(dir.path(), "s2"), super::super::UNBOUND);
        let text = execute(
            dir.path(),
            "s2",
            &json!({"code":"return browserUse.help()","ensure_page":false}),
            false,
        )
        .await
        .unwrap();
        let text = text.as_str().unwrap();
        assert!(
            text.contains("run_script OK") && text.contains("\"backend\":\"native\""),
            "{text}"
        );
        let id = session::task_id("s2");
        assert!(text.contains(&format!("task_id={id}")));
        assert_eq!(binding_hint(dir.path(), "s2"), bound(id));
        // The dsb binding store is untouched.
        assert!(!crate::data_layout::DataLayout::from_root(dir.path())
            .state_dir("browser-bindings")
            .exists());
        // Page work without a page is refused inside the script, with nothing sent.
        let error = execute(
            dir.path(),
            "s2",
            &json!({"code":"return await page.title()","ensure_page":false}),
            false,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("no_page"), "{error:#}");
        assert!(super::super::classify_failure(&error).is_none());
        // The explicit task ID of this session is accepted.
        let closed = execute(dir.path(), "s2", &json!({"code":"await browserUse.close({}); return 'done'","ensure_page":false,"task_id":id.to_string()}), false)
            .await
            .unwrap();
        assert!(closed.as_str().unwrap().contains("result: done"));
    }

    #[tokio::test]
    async fn recovery_check_never_opens_a_page() {
        let dir = tempfile::tempdir().unwrap();
        let target = |session: &str, id| BrowserTarget {
            base: NATIVE_BASE.into(),
            session: session.into(),
            id,
        };
        // Nothing was ever bound.
        assert_eq!(
            check_origin(dir.path(), "s3", &target("s3", 1)).await,
            OriginCheck::Failed
        );
        execute(
            dir.path(),
            "s3",
            &json!({"code":"return 1","ensure_page":false}),
            false,
        )
        .await
        .unwrap();
        let id = session::task_id("s3");
        // Wrong session, wrong ID, dsb target: no look at all.
        assert_eq!(
            check_origin(dir.path(), "s3", &target("other", id)).await,
            OriginCheck::Failed
        );
        assert_eq!(
            check_origin(dir.path(), "s3", &target("s3", id + 1)).await,
            OriginCheck::Failed
        );
        let dsb = BrowserTarget {
            base: "http://127.0.0.1:10049".into(),
            session: "s3".into(),
            id,
        };
        assert_eq!(
            check_origin(dir.path(), "s3", &dsb).await,
            OriginCheck::Failed
        );
        // Bound but no live page: closed, and still no page afterwards.
        assert_eq!(
            check_origin(dir.path(), "s3", &target("s3", id)).await,
            OriginCheck::Closed
        );
        let controller = session::current(&paths(dir.path(), "s3")).unwrap();
        assert!(controller.slot.lock().await.is_none());
    }

    #[test]
    fn native_definition_lists_only_what_it_supports() {
        let definition = definition();
        assert_eq!(definition.name, "Browser");
        let text = &definition.description;
        assert!(!text.contains("dsb -e") && !text.contains("prefer precise getByRole"));
        for supported in [
            "page.goto",
            "page.evaluate",
            "locator",
            "getBrowserState",
            "browserUse.close",
        ] {
            assert!(text.contains(supported), "{supported}");
        }
        assert!(text.contains("Not supported here"));
        let properties = definition.input_schema["properties"].as_object().unwrap();
        assert!(!properties.contains_key("profile") && !properties.contains_key("attach_images"));
        assert_eq!(
            definition.input_schema["properties"]["code"]["description"],
            "Async JavaScript body, up to 1 MiB."
        );
        // Stable across calls, so the cached tool prefix does not change.
        assert_eq!(
            serde_json::to_string(&definition.input_schema).unwrap(),
            serde_json::to_string(&super::definition().input_schema).unwrap()
        );
    }
}
