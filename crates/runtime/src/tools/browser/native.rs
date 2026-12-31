//! The native Browser backend: QuickJS → Rust → CDP → a Chrome this host owns.
//!
//! The default Browser (`DEEPSEEK_CODE_BROWSER_BACKEND` unset or `native`; the
//! old value `dsb` is refused with a migration message). Nothing here
//! discovers, probes or contacts dsb, Java, Node.js,
//! Python, an MCP browser service or the Desktop Bridge, and a failure never
//! falls back to them. Vault references are expanded only inside a Vault
//! scope and their results withheld. Named CLI sessions stay locked while attached.

use super::{failure, frontend::{self, Tickets}, BrowserError, BrowserFailure, BrowserTarget, OriginCheck, OriginFailure};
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
    Native,
}

/// The native Browser is the default; the old dsb backend is gone.
pub(crate) fn kind_from(value: Option<&str>) -> Result<Kind> {
    match value.map(str::trim) {
        None | Some("") | Some("native") => Ok(Kind::Native),
        Some("dsb") => anyhow::bail!("{BACKEND_ENV}=dsb is no longer supported: the Browser is built into dcl now (no dsb, Java or Node.js). Unset {BACKEND_ENV} or set it to \"native\"; no script sent"),
        Some(_) => anyhow::bail!("{BACKEND_ENV} must be \"native\" (the default) or unset; no script sent"),
    }
}

/// The backend chosen by the host for this process.
pub(crate) fn selected() -> Result<Kind> {
    kind_from(std::env::var(BACKEND_ENV).ok().as_deref())
}

pub(crate) fn is_selected() -> bool {
    matches!(selected(), Ok(Kind::Native))
}

pub(super) fn paths(root: &Path, session: &str) -> Paths {
    let layout = crate::data_layout::DataLayout::from_root(root);
    let mut paths = Paths::new(
        &layout.state_dir("browser-native"),
        &layout.cache_dir("tool-outputs").join("browser-native"),
        session,
    );
    // Unit tests own and delete profiles inside their temporary data roots.
    #[cfg(not(test))]
    if let Some(profiles) = session::shared_profiles_dir() {
        paths = paths.with_profiles(profiles);
    }
    // DeepSeek Code's own data (Vault, sessions, settings) is never uploaded.
    paths.protected.push(root.to_owned());
    paths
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

enum State {
    Connected(Option<String>),
    Disconnected,
    Busy,
    OwnedElsewhere,
    Unknown,
}

fn local_state(controller: &session::NativeSession) -> State {
    let Some(_run) = controller.begin() else { return State::Busy };
    let Ok(mut slot) = controller.slot.try_lock() else { return State::Busy };
    match slot.as_mut().and_then(|page| page.alive().then_some(page)) {
        Some(page) => State::Connected(page.cli_session().map(str::to_owned)),
        None => State::Disconnected,
    }
}

pub(super) fn active(root: &Path, session: &str) -> bool {
    session::current(&paths(root, session)).is_some_and(|c| matches!(local_state(&c), State::Connected(_) | State::Busy))
}

// A saved ID tells us nothing about the page in another process. Probe the
// existing lock without creating a binding, starting Chrome or stealing it.
fn state(paths: &Paths) -> State {
    if let Some(controller) = session::current(paths) {
        return local_state(&controller);
    }
    match std::fs::OpenOptions::new().write(true).open(&paths.lock) {
        Ok(lock) => match lock.try_lock() {
            Ok(()) => State::Disconnected,
            Err(std::fs::TryLockError::WouldBlock) => State::OwnedElsewhere,
            Err(_) => State::Unknown,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::Disconnected,
        Err(_) => State::Unknown,
    }
}

pub(crate) fn binding_hint(root: &Path, session: &str) -> String {
    let paths = paths(root, session);
    let status = match state(&paths) {
        State::Connected(Some(name)) => format!("Browser: connected; page: open. CLI session: {name}."),
        State::Connected(None) => "Browser: connected; page: open.".into(),
        State::Busy => "Browser: busy; page: not checked.".into(),
        State::OwnedElsewhere => "Browser: controlled by another process; page: unknown.".into(),
        State::Unknown => "Browser: owner unavailable; page: unknown.".into(),
        State::Disconnected => "Browser: not connected; page: none.".into(),
    };
    match session::saved_binding(&paths) {
        Ok(Some(id)) => format!("{status} task_id={id}"),
        Ok(None) => status,
        Err(e) => format!("{status} Task binding unavailable: {e}"),
    }
}

pub(crate) fn definition() -> super::super::ToolDefinition {
    super::super::ToolDefinition {
        name: "Browser".into(),
        summary: Some("Run browser JavaScript in a native, sandboxed QuickJS realm that drives a visible Chrome owned by this session".into()),
        description: r#"Run one async JavaScript body against this session's own visible Chrome page (native backend). Pass code directly, not a file or steps; put values in args (browserUse.args), never in code. Scripts have no URL class: build addresses as strings.
Typical: await page.goto(browserUse.args.url); return await browserUse.snapshot(); then act on its @refs: await page.fill('@1', browserUse.args.account); return await page.clickAndObserve('@2');
Core: page.goto/goBack/reload/title/url, page.evaluate(fn, arg) (runs in the page; pass one JSON arg), locators page.locator(css), getByRole(role, {name}), getByText, getByLabel, getByPlaceholder, getByTestId (nth/first/last; open shadow roots included), fill, click, check, selectOption, press, type, textContent, inputValue, inspect(selector) (actionable, covered, focused; no values), expect(locator|page); browserUse.snapshot({limit, scope, mode:'diff'}) (compact view with @N references usable as selectors; STALE_REF after the element is replaced); page.clickAndObserve(selector) and browserUse.observe() (only what changed); page.waitForAny([{type:'account'|'password'|'verification-code'|'error'|'navigation'}, {role, name}, {selector}, {text}], {timeout,frames:'all'}) for nested frames (matched, index, frame path, ref when available); page.frameLocator(css) (iframes of other sites too) and page.frames(); await page.frame({name}).url()/evaluate(fn, arg); page.waitForFunction(fn, arg) (in the page, until truthy, also across a navigation); browserUse.signInState(); browserUse.close({}).
More: browserUse.help(topic) with ensure_page:false; topics snapshot, locators, actions, waiting, frames, network, downloads, uploads, dialogs, popups, keys, expect, signin, human, profiles, addresses.
Profiles: without profile the page uses a temporary profile removed on close; profile:'name' keeps sign-ins and cookies across closes and restarts (while another task has it open, this one gets its own window in that browser). browserUse.close({}) ends this task's browser, browserUse.closeTab() closes a tab this task may close, browserUse.detach() leaves another browser's tab open.
SSH: for a user-authorized running local browser-use CLI session, use session:'NAME' instead of profile on the first plain call (return await browserUse.status()). CLI run reports BUSY until browserUse.detach(); reuse this page without session, including for foreground Vault with ensure_page:false after checking the HTTPS origin. No raw endpoint. A new Chrome opens on the user's own desktop by itself when the terminal has no display; pass display:':N' only when the user names another one.
Work efficiently: one snapshot per page, then refs and diffs; fill a whole form and submit in one call; after a click or upload that loads data, wait for the outcome in that same call (waitForAny, waitForFunction), because an immediate read only shows 'Loading…' (wait for something the old page did not have, or it returns at once); return only the fields you need; no fixed sleeps; no full HTML or screenshots unless needed.
Results are compact (output:'normal' or 'debug' for more). A failure starts with its outcome: NOT_DISPATCHED (that step was not sent; check earlier steps), READ_FAILED, FAILED, HUMAN_REQUIRED, or OUTCOME_UNKNOWN (never replay; look at the page first). Check business results yourself.
Human verification: never solve or click it; tell the user, and after they complete it in the visible window call browserUse.resumeAfterVerification({timeout}) in a new call.
Vault references (vault://name/field) go in args values only; that call returns only fixed words. To save a newly issued credential on an HTTPS page, the whole script is browserUse.saveToVault() with only args {origin,selector,name,field} and optional description (see dc-vault); to open a login link, the whole script is browserUse.openLoginLink() with args {origin,ref}. Never return secrets.
With a host-configured CDP endpoint (possibly a remote Windows or Linux machine) the page is a new tab there; browserUse.targets() lists its pages and, in a separate call with ensure_page:false, browserUse.attach({targetId}) switches to one. Addresses are host settings, never script arguments.
Not supported here and they fail: clicking by element index, page.on/waitForEvent, solving human checks, uploading sensitive files. Payments, deletions, messages and authorizations still need the user's confirmation. Never close another task."#.into(),
        input_schema: json!({"type":"object","additionalProperties":false,"required":["code"],"properties":{
            "description":{"type":"string","description":format!("{} The label and code are visible; never include secrets in either.", super::super::SCRIPT_LABEL_DESCRIPTION)},
            "code":{"type":"string","minLength":1,"description":"Async JavaScript body, up to 1 MiB."},
            "args":{"type":"object","description":"JSON values available as browserUse.args. String values may be Vault references (vault://name/field)."},
            "state":{"type":"boolean","description":"Also return the final page URL (without query) and title."},
            "timeout_ms":{"type":"integer","minimum":1,"maximum":900000,"description":"Total time for the script and all its steps; default 300000."},
            "ensure_page":{"type":"boolean","description":"Open a visible page if none is open. Default true; false for help, close or a read-only check."},
            "output":{"type":"string","enum":["compact","normal","debug"],"description":"How much to return; default compact."},
            "attach_images":{"type":"boolean","description":"Attach the last two screenshots this call took with page.screenshot() or locator.screenshot() so you can see them. Off by default; prefer browserUse.snapshot(). Not with Vault values."},
            "profile":{"type":"string","description":"A persistent profile name (sign-ins stay), or \"temporary\"; default: this task's last choice, else temporary."},
            "session":{"type":"string","pattern":"^[A-Za-z0-9_-]{1,64}$","description":"Attach a running local browser-use session's tab (Unix). No profile or display. Detach before switching."},
            "display":{"type":"string","pattern":"^:[0-9]{1,5}$","description":"Verified local Linux X11 display for a new Chrome only. Does not change the host environment."},
            "task_id":{"description":"Only this session's own native task ID.","anyOf":[{"type":"string"},{"type":"integer"}]}
        }}),
    }
}

/// What kind of call this is. Calls that touch the Vault or a protected
/// login link withhold what the page could echo back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Plain,
    /// Args hold Vault references, expanded only for this call.
    Vault,
    /// browserUse.saveToVault(): the fixed save script.
    Save,
    /// browserUse.openLoginLink(): the fixed navigation with a one-use ticket.
    Login,
}

/// The fixed navigation behind a login ticket. The URL never reaches model code.
const LOGIN_NAVIGATE: &str = r#"if ((await page.evaluate(() => location.origin)) !== browserUse.args.origin) throw Error('Page changed');
await page.goto(browserUse.args.url);"#;

/// Refusals that need no page, no lock and no Chrome.
fn validate(
    input: &Value,
    nested: bool,
) -> Result<(String, Value, bool, bool, Duration, Option<i64>, Mode, Output, Option<session::ProfileChoice>, bool)> {
    let obj = input.as_object().context("Expected Browser input object")?;
    ensure!(
        obj.keys().all(|key| matches!(
            key.as_str(),
            "code"
                | "description"
                | "args"
                | "state"
                | "profile"
                | "session"
                | "display"
                | "attach_images"
                | "timeout_ms"
                | "task_id"
                | "ensure_page"
                | "sensitive"
                | "output"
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
        !code.contains("vault://"),
        "Put Vault references in Browser args values, not code"
    );
    let only = |keys: &[&str]| obj.keys().all(|k| keys.contains(&k.as_str()));
    let save = deepseek_code_vault::is_browser_save(code);
    ensure!(
        save || !code.contains("saveToVault"),
        "browserUse.saveToVault() must be the whole script, with origin, selector, name and field in args. No script sent."
    );
    let login = code == crate::tools::login_links::OPEN;
    ensure!(
        login || !code.contains("openLoginLink"),
        "Login link requires exactly browserUse.openLoginLink() with args {{origin,ref}}"
    );
    let references = super::has_reference(&args)?;
    let mode = if save {
        ensure!(
            only(&["code", "args", "description"]) && !references,
            "Vault save accepts only origin, selector, name and field in args"
        );
        Mode::Save
    } else if login {
        ensure!(
            only(&["code", "args", "description"])
                && args.as_object().is_some_and(|o| o.len() == 2)
                && !references,
            "Login link requires exactly browserUse.openLoginLink() with args {{origin,ref}}"
        );
        Mode::Login
    } else if references {
        Mode::Vault
    } else {
        Mode::Plain
    };
    ensure!(!super::starts_task(code), "browserUse.start() is not part of the Browser: it opens its page itself (ensure_page), and profile: \"NAME\" picks a persistent profile. No script sent");
    let profile = match obj.get("profile") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => Some(session::ProfileChoice::parse(name).map_err(|e| anyhow::anyhow!("{e}; no script sent"))?),
        Some(_) => anyhow::bail!("profile must be a name or \"temporary\"; no script sent"),
    };
    let flag = |key: &str| {
        obj.get(key).map_or(Ok(None), |v| {
            v.as_bool()
                .map(Some)
                .with_context(|| format!("Expected boolean {key}"))
        })
    };
    // Screenshots are attached only to a plain call: a call that saw
    // credentials could show them on screen.
    let attach = flag("attach_images")?.unwrap_or(false);
    ensure!(!attach || mode == Mode::Plain, "attach_images is not available in a call that uses the Vault, saves to it or opens a login link. No script sent");
    ensure!(
        flag("sensitive")? != Some(true),
        "sensitive is not supported by the native Browser; no script sent"
    );
    // Never report page state from a call that saw a credential.
    let state = flag("state")?.unwrap_or(false) && mode == Mode::Plain;
    // Saving and login links act on the page the user is looking at.
    let ensure_page = flag("ensure_page")?.unwrap_or(true) && matches!(mode, Mode::Plain | Mode::Vault);
    if let Some(name) = obj.get("session") {
        ensure!(cfg!(unix) && name.as_str().is_some_and(session::valid_session_name),
            "session must be a local browser-use session name on Unix; no script sent");
        ensure!(profile.is_none() && !obj.contains_key("display"),
            "session attaches to a running Chrome; omit profile and display. No script sent");
    }
    if let Some(display) = obj.get("display") {
        let number = display.as_str().and_then(|v| v.strip_prefix(':')).unwrap_or_default();
        ensure!(cfg!(target_os = "linux") && (1..=5).contains(&number.len())
            && number.bytes().all(|b| b.is_ascii_digit()) && number.parse::<u16>().is_ok(),
            "display must be a verified local Linux X11 display (:N); no script sent");
        ensure!(ensure_page && mode == Mode::Plain,
            "Use display on the first plain Browser call to open a page; no script sent");
    }
    let ms = obj
        .get("timeout_ms")
        .map_or(Some(300_000), Value::as_u64)
        .filter(|ms| (1..=900_000).contains(ms))
        .context("Expected timeout_ms in 1..900000")?;
    let requested = input
        .get("task_id")
        .map(super::task_number)
        .transpose()?;
    let output = match obj.get("output").map(Value::as_str) {
        None => Output::default_from_env(),
        Some(Some("compact")) => Output::Compact,
        Some(Some("normal")) => Output::Normal,
        Some(Some("debug")) => Output::Debug,
        Some(_) => anyhow::bail!("output must be compact, normal or debug"),
    };
    Ok((
        code.to_owned(),
        args,
        state,
        ensure_page,
        Duration::from_millis(ms),
        requested,
        mode,
        output,
        profile,
        attach,
    ))
}

/// How much of a call's result goes back to the model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Output {
    /// The result and only what the next step needs (default).
    Compact,
    /// The structured fields without the step log.
    Normal,
    /// Normal plus steps and this call's timings, masked like the rest.
    Debug,
}

impl Output {
    fn default_from_env() -> Self {
        match std::env::var("DEEPSEEK_CODE_BROWSER_OUTPUT").ok().as_deref() {
            Some("normal") => Self::Normal,
            Some("debug") => Self::Debug,
            _ => Self::Compact,
        }
    }
}

/// How this host opens a page: a configured CDP endpoint (local or remote)
/// gets a new tab; otherwise a Chrome this host launches.
fn opener(
    display: Option<&str>,
    paths: &Paths,
    profile: Option<&session::ProfileChoice>,
) -> Result<session::Opener> {
    if let Some(endpoint) = browser_use_rs::Endpoint::from_env()? {
        ensure!(display.is_none(), "display cannot change a configured CDP browser; no script sent");
        return Ok(session::Opener::Attach {
            endpoint,
            timeout: Duration::from_secs(30),
        });
    }
    let headless = display.is_none() && std::env::var(HEADLESS_ENV).is_ok_and(|v| v == "1");
    let mut blockers = Vec::new();
    #[allow(unused_mut)]
    let mut chosen = display.map(str::to_owned);
    #[cfg(all(unix, not(target_os = "macos")))]
    if !headless
        && display.is_none()
        && !["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
    {
        // Over SSH or in a service: this user's own desktop session names the
        // one display where a visible Chrome belongs. Unit tests never use it.
        #[cfg(all(target_os = "linux", not(test)))]
        {
            chosen = desktop_display(Path::new("/proc"));
        }
        if chosen.is_none() {
            blockers.push("No display is available (DISPLAY or WAYLAND_DISPLAY), and this user has no single local desktop session. Use display only for a verified local X11 desktop or session to attach to a running browser-use session.".to_owned());
        }
    }
    if let Some(session::ProfileChoice::Named(name)) = profile {
        if session::profile_joinable(paths, name) {
            // A window in that browser, on the display it already has.
            blockers.clear();
        } else if session::profile_in_use(paths, name) {
            blockers.push(session::profile_busy_message(&paths.profiles, name));
        }
    }
    ensure!(blockers.is_empty(), "{}", blockers.join("\n"));
    let mut options = browser_use_rs::LaunchOptions::discover()?;
    options.display = chosen;
    options.headless = headless;
    Ok(session::Opener::Launch(options))
}

/// The display of this user's own desktop session, when there is exactly one.
#[cfg(target_os = "linux")]
#[cfg_attr(test, allow(dead_code))]
fn desktop_display(proc: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let uid = rustix::process::geteuid().as_raw();
    let mut candidate = None;
    for entry in std::fs::read_dir(proc).ok()?.flatten() {
        if entry.file_name().to_string_lossy().parse::<u32>().is_err()
            || !entry.metadata().is_ok_and(|m| m.is_dir() && m.uid() == uid)
        {
            continue;
        }
        let dir = entry.path();
        let Ok(exe) = std::fs::read_link(dir.join("exe")) else {
            continue;
        };
        if !matches!(
            exe.file_name().and_then(|n| n.to_str()),
            Some(
                "xfce4-session"
                    | "gnome-session"
                    | "gnome-session-binary"
                    | "ksmserver"
                    | "mate-session"
            )
        ) {
            continue;
        }
        let Ok(env) = std::fs::read(dir.join("environ")) else {
            continue;
        };
        for field in env.split(|b| *b == 0) {
            let Some(n) = field.strip_prefix(b"DISPLAY=:") else {
                continue;
            };
            if (1..=5).contains(&n.len()) && n.iter().all(u8::is_ascii_digit) {
                let value = format!(":{}", std::str::from_utf8(n).ok()?);
                if candidate.as_ref().is_some_and(|prev| prev != &value) {
                    return None;
                }
                candidate = Some(value);
            }
        }
    }
    candidate
}

// The tool loop displays only the outer message. Flatten startup failures here,
// before any script runs, never including dynamic details for protected calls.
fn startup_error(
    mode: Mode,
    stage: &str,
    cause: anyhow::Error,
) -> anyhow::Error {
    if mode != Mode::Plain {
        return failure(
            None,
            format!("{stage}; no script sent. Details withheld for this protected call."),
        );
    }
    failure(None, format!("{stage}: {cause:#}\nNo script sent."))
}

#[cfg(unix)]
async fn connect_cli(paths: &Paths, name: &str) -> Result<browser_use_rs::ControlledPage> {
    use browser_use_rs::managed::Managed;
    #[cfg(not(test))]
    let managed = Managed::new(Some(name))?;
    #[cfg(test)]
    let managed = Managed {
        name: name.into(),
        dir: paths.profiles.parent().unwrap().to_owned(),
        profiles: paths.profiles.clone(),
    };
    managed.connect(paths).await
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
    links: Option<&crate::tools::login_links::LoginLinks>,
) -> Result<Value> {
    if let Some(client) = frontend::client(root, session) {
        let (_, _, _, _, _, _, mode, ..) = validate(input, nested)?;
        ensure!(!matches!(mode, Mode::Vault | Mode::Save), "Browser Vault access requires an authorized local foreground turn; no script sent");
        ensure!(mode != Mode::Login || links.is_some(), "Protected login links require a direct Browser call");
        return client.run(input, links).await;
    }
    execute_here(root, session, input, nested, links.map(Tickets::Local)).await
}

pub(super) async fn execute_here(
    root: &Path,
    session: &str,
    input: &Value,
    nested: bool,
    links: Option<Tickets<'_>>,
) -> Result<Value> {
    let started = std::time::Instant::now();
    let result = call(root, session, input, nested, links).await;
    // Only calls that reached this session's page count; refusals do not.
    if !session.is_empty() && session::saved_binding(&paths(root, session)).ok().flatten().is_some() {
        record(root, session, started.elapsed(), &result).await;
    }
    result
}

/// Adds this call to the session's Browser diagnostics (`dcl browser stats`).
async fn record(root: &Path, session: &str, took: Duration, result: &Result<Value>) {
    let paths = paths(root, session);
    let mut call = session::CallStats {
        script_ms: took.as_millis() as u64,
        ..Default::default()
    };
    match result {
        Ok(value) => call.output_bytes = value.as_str().map_or(0, str::len) as u64,
        Err(error) => {
            call.output_bytes = format!("{error:#}").len() as u64;
            call.failed = true;
            call.unknown = super::classify_failure(error) == Some(BrowserFailure::OutcomeUnknown);
        }
    }
    if let Some(controller) = session::current(&paths) {
        if let Some(page) = controller.slot.lock().await.as_mut() {
            call.page = page.stats(true);
        }
    }
    session::record_call(&paths, &call);
}

/// What `dcl browser stats` shows for the session `session`, or for the
/// session that used the Browser last.
pub(crate) fn stats_report(root: &Path, session: Option<&str>, json: bool) -> Result<String> {
    let stats = match session {
        Some(session) => session::read_stats(&paths(root, session)),
        None => {
            let dir = crate::data_layout::DataLayout::from_root(root).state_dir("browser-native");
            std::fs::read_dir(&dir)
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().ends_with("-stats.json"))
                .filter_map(|e| serde_json::from_slice::<session::SessionStats>(&std::fs::read(e.path()).ok()?).ok())
                .max_by_key(|s| s.updated)
        }
    };
    let Some(stats) = stats else {
        return Ok("No Browser diagnostics yet: no native Browser call was recorded.".into());
    };
    if json {
        return Ok(serde_json::to_string_pretty(&stats)?);
    }
    Ok(session::stats_table(&stats))
}

/// `dcl browser profiles`: the persistent profiles and whether each is in use.
pub(crate) fn profiles_report(root: &Path, json: bool) -> Result<String> {
    let list = session::list_profiles(&paths(root, "profiles"));
    if json {
        return Ok(serde_json::to_string_pretty(&list)?);
    }
    if list.is_empty() {
        return Ok("No persistent Browser profiles. A Browser call with profile: \"name\" creates one.".into());
    }
    let mut out = String::from("Browser profiles\n\n");
    for p in list {
        out.push_str(&format!("{:<24}{}\n", p.name, if p.in_use { "in use" } else { "free" }));
    }
    Ok(out)
}

/// `dcl browser delete-profile NAME --yes`: removes a persistent profile and
/// its sign-ins. Refused while it is in use.
pub(crate) fn delete_profile(root: &Path, name: &str) -> Result<()> {
    session::delete_profile(&paths(root, "profiles"), name)
}

/// `dcl browser extensions ...`: the person's own settings for a persistent
/// profile's extensions. Applied when the profile's browser next starts.
pub(crate) fn extensions_command(
    root: &Path,
    verb: &str,
    profile: Option<&str>,
    value: Option<&str>,
    json: bool,
) -> Result<String> {
    let paths = paths(root, "profiles");
    let need = |what: Option<&str>, label: &str| what.map(str::to_owned).with_context(|| format!("Name the {label}"));
    let id_of = |value: &str| -> Result<String> {
        let dir = Path::new(value);
        if dir.is_dir() {
            return session::unpacked_extension_id(dir);
        }
        ensure!(browser_use_rs::is_extension_id(value), "{value} is neither an extension folder nor a 32-letter extension ID");
        Ok(value.to_owned())
    };
    let later = |name: &str| {
        if session::profile_in_use(&paths, name) {
            format!("The profile {name} is in use: it takes effect after its browser closes and starts again.")
        } else {
            format!("It takes effect the next time the profile {name} starts.")
        }
    };
    match verb {
        "list" => {
            let mut names: Vec<String> = session::list_profiles(&paths).into_iter().map(|p| p.name).collect();
            if let Some(name) = profile {
                names.retain(|n| n == name);
                if names.is_empty() {
                    names.push(name.to_owned());
                }
            }
            let mut report = Vec::new();
            for name in &names {
                let setup = session::profile_extensions(&paths, name)?;
                let load: Vec<Value> = setup
                    .iter()
                    .flat_map(|s| s.load.iter())
                    .map(|dir| {
                        let id = session::unpacked_extension_id(dir).unwrap_or_default();
                        let disabled = setup.as_ref().is_some_and(|s| s.disabled.contains(&id));
                        json!({"folder": dir, "id": id, "enabled": !disabled})
                    })
                    .collect();
                report.push(json!({
                    "profile": name,
                    "extensions": setup.is_some(),
                    "unpacked": load,
                    "disabled": setup.as_ref().map(|s| s.disabled.clone()).unwrap_or_default(),
                    "vaultTrusted": setup.as_ref().map(|s| s.vault_trusted.clone()).unwrap_or_default(),
                    "toRemove": setup.as_ref().map(|s| s.uninstall.clone()).unwrap_or_default(),
                }));
            }
            if json {
                return Ok(serde_json::to_string_pretty(&report)?);
            }
            if report.is_empty() {
                return Ok("No persistent Browser profiles yet. `dcl browser extensions add --profile NAME DIR` sets one up with an extension.".into());
            }
            let mut out = String::from("Browser extensions by profile
");
            for r in &report {
                out.push_str(&format!("
{}: {}
", r["profile"].as_str().unwrap_or_default(), if r["extensions"] == true { "extensions on" } else { "no extensions" }));
                for e in r["unpacked"].as_array().into_iter().flatten() {
                    out.push_str(&format!("  {} {} ({})
", e["id"].as_str().unwrap_or_default(), e["folder"].as_str().unwrap_or_default(), if e["enabled"] == true { "on" } else { "off" }));
                }
                for (key, label) in [("disabled", "off"), ("vaultTrusted", "trusted with Vault values"), ("toRemove", "removed at next start")] {
                    let list: Vec<&str> = r[key].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    if !list.is_empty() {
                        out.push_str(&format!("  {label}: {}
", list.join(", ")));
                    }
                }
            }
            out.push_str("
Extensions installed from the Chrome Web Store in a profile's browser are listed there by browserUse.extensions().
");
            Ok(out)
        }
        "add" => {
            let name = need(profile, "profile (--profile NAME)")?;
            let folder = need(value, "unpacked extension folder")?;
            let dir = Path::new(&folder)
                .canonicalize()
                .with_context(|| format!("the extension folder {folder} does not exist"))?;
            ensure!(dir.join("manifest.json").is_file(), "{} has no manifest.json; name the unpacked extension's folder", dir.display());
            let id = session::unpacked_extension_id(&dir)?;
            session::change_profile_extensions(&paths, &name, true, |s| {
                if !s.load.contains(&dir) {
                    s.load.push(dir.clone());
                }
                s.uninstall.retain(|u| u != &id);
                Ok(())
            })?;
            Ok(format!("Added the extension {id} ({}) to the profile {name}. {}", dir.display(), later(&name)))
        }
        "remove" => {
            let name = need(profile, "profile (--profile NAME)")?;
            let id = id_of(&need(value, "extension folder or ID")?)?;
            let changed = session::change_profile_extensions(&paths, &name, false, |s| {
                s.load.retain(|dir| session::unpacked_extension_id(dir).ok().as_deref() != Some(id.as_str()));
                s.disabled.retain(|d| d != &id);
                s.vault_trusted.retain(|d| d != &id);
                if !s.uninstall.contains(&id) {
                    s.uninstall.push(id.clone());
                }
                Ok(())
            })?;
            ensure!(changed.is_some(), "The profile {name} has no extensions");
            Ok(format!("The extension {id} will be removed from the profile {name}, with its settings. {} An extension from the Chrome Web Store is removed in Chrome itself (chrome://extensions).", later(&name)))
        }
        "enable" | "disable" | "trust" | "untrust" => {
            let name = need(profile, "profile (--profile NAME)")?;
            let id = id_of(&need(value, "extension folder or ID")?)?;
            let changed = session::change_profile_extensions(&paths, &name, false, |s| {
                let list = if matches!(verb, "enable" | "disable") { &mut s.disabled } else { &mut s.vault_trusted };
                list.retain(|d| d != &id);
                if matches!(verb, "disable" | "trust") {
                    list.push(id.clone());
                }
                Ok(())
            })?;
            ensure!(changed.is_some(), "The profile {name} has no extensions; `dcl browser extensions add` sets them up");
            let what = match verb {
                "enable" => "turned on",
                "disable" => "turned off",
                "trust" => "allowed in a browser that types Vault values",
                _ => "no longer allowed near Vault values",
            };
            Ok(format!("The extension {id} is {what} for the profile {name}. {}", later(&name)))
        }
        "on" => {
            let name = need(profile, "profile (--profile NAME)")?;
            session::change_profile_extensions(&paths, &name, true, |_| Ok(()))?;
            Ok(format!("The profile {name} runs extensions; extensions installed from the Chrome Web Store in its browser stay with it. {}", later(&name)))
        }
        "off" => {
            let name = need(profile, "profile (--profile NAME)")?;
            session::turn_off_extensions(&paths, &name)?;
            Ok(format!("The profile {name} runs without extensions; their files and settings stay in the profile. {}", later(&name)))
        }
        other => anyhow::bail!("Unknown extensions command {other}"),
    }
}

pub(super) fn busy() -> anyhow::Error {
    failure(Some(BrowserFailure::Busy), "Another Browser call of this session is running; wait for it to finish. No script sent")
}

async fn call(
    root: &Path,
    session: &str,
    input: &Value,
    nested: bool,
    links: Option<Tickets<'_>>,
) -> Result<Value> {
    ensure!(!session.is_empty(), "Browser requires a session");
    let (code, mut args, state, ensure_page, timeout, requested, mode, output, profile, attach) =
        validate(input, nested)?;
    // Check access before any page is touched or any value is read.
    let vault = match mode {
        Mode::Vault | Mode::Save => Some(super::super::vault::current().context(
            "Browser Vault access requires an authorized local foreground turn; no script sent",
        )?),
        _ => None,
    };
    if mode == Mode::Login {
        ensure!(
            links.is_some(),
            "Protected login links require a direct Browser call outside plan mode, subagents and scripts"
        );
    }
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
                Some(BrowserFailure::OwnedElsewhere),
                "Another process owns this session's Browser. Use the owning terminal; do not retry here or force a restart. No script sent",
            ))
        }
        Err(OpenError::Failed(e)) => {
            return Err(startup_error(
                mode,
                "Cannot open the native Browser session",
                e,
            ))
        }
    };
    let id = controller.id;
    let Some(_running) = controller.begin() else {
        return Err(busy());
    };
    let mut notes = Vec::new();
    let cli = input.get("session").and_then(Value::as_str);
    let display = input.get("display").and_then(Value::as_str);
    // A live connection needs neither a launcher nor a display. Never replace
    // it implicitly, even when the next call carries a different selector.
    if controller.has_live_page().await {
        let slot = controller.slot.lock().await;
        let attached = slot.as_ref().and_then(|page| page.cli_session());
        ensure!(cli.is_none() || attached == cli,
            "SESSION_MISMATCH: detach or close this task's page before switching sessions; no script sent");
        // Naming the display the page already uses changes nothing.
        ensure!(display.is_none() || display == controller.page_display().as_deref(),
            "A page is already open on another display; omit display or close it before switching. No script sent");
        if let Some(wanted) = profile {
            ensure!(attached.is_none() && controller.page_profile().as_ref() == Some(&wanted),
                "PROFILE_MISMATCH: close or detach this task's page before switching profiles; no script sent");
        }
    } else if let Some(name) = cli {
        ensure!(ensure_page && mode == Mode::Plain,
            "No attached page. Connect first with session and a plain status call; no script sent");
        #[cfg(unix)]
        {
            let page = connect_cli(&paths, name)
                .await
                .map_err(|e| startup_error(mode, "Cannot attach CLI session", e))?;
            *controller.slot.lock().await = Some(page);
            notes.extend(controller.take_lost());
        }
        #[cfg(not(unix))]
        anyhow::bail!("Local CLI session {name} needs Unix; no script sent");
    } else if ensure_page {
        let options = opener(display, &paths, profile.as_ref())
            .map_err(|e| startup_error(mode, "Could not open a native page", e))?;
        match controller.ensure_page_with(&options, profile).await {
            Ok(note) => {
                notes.extend(note);
                if let (None, session::Opener::Launch(launched)) = (display, &options) {
                    let joined = controller.slot.lock().await.as_ref().is_some_and(|page| page.joined());
                    if let Some(found) = launched.display.as_ref().filter(|_| !joined) {
                        notes.push(format!("This terminal has no display, so Chrome opened on your desktop {found}."));
                    }
                }
            }
            Err(e) => {
                return Err(startup_error(
                    mode,
                    "Could not open a native page",
                    e,
                ))
            }
        }
    } else {
        notes.extend(controller.take_lost());
    }
    // An extension can read what is typed into a page: Vault values go only
    // to a browser whose enabled extensions the person trusted with them.
    if matches!(mode, Mode::Vault | Mode::Save) {
        let untrusted = match controller.slot.lock().await.as_ref() {
            Some(page) => page.untrusted_extensions().await.unwrap_or_else(|_| vec!["(unknown)".into()]),
            None => Vec::new(),
        };
        ensure!(
            untrusted.is_empty(),
            "VAULT_EXTENSIONS: this browser runs extensions that could read what is typed on the page ({}). Use a profile without extensions, or the person trusts one with `dcl browser extensions trust --profile NAME ID`. No script sent",
            untrusted.join(", ")
        );
    }
    match mode {
        Mode::Save => {
            ensure!(
                controller.has_live_page().await,
                "Vault save requires an active page"
            );
            let access = vault.as_ref().expect("checked above");
            let plan = super::save::SavePlan::new(args, access)?;
            let done = script::run(
                controller.slot.clone(),
                super::save::SAVE_JS,
                plan.args.clone(),
                Duration::from_secs(10),
                deepseek_code_toolscript::Cancellation::new(),
            )
            .await;
            // Nothing from the page but the ciphertext crosses this boundary.
            let result = match done {
                Ok(done) => done.result,
                Err(ScriptFailure::OutcomeUnknown { .. }) => {
                    return Err(unknown(session, id, super::save::SAVE_FAILED.into()))
                }
                Err(_) => return Err(failure(None, super::save::SAVE_FAILED)),
            };
            let saved = plan.finish(&result, access)?;
            return Ok(Value::String(saved));
        }
        Mode::Login => {
            let links = links.expect("checked above");
            let origin = args["origin"].as_str().context("Missing login origin")?.to_owned();
            let reference = args["ref"].as_str().context("Missing login reference")?.to_owned();
            ensure!(
                controller.has_live_page().await,
                "Open the sign-in page first"
            );
            ensure!(
                controller.origin().await.flatten().as_deref() == Some(origin.as_str()),
                "Open the authorized sign-in origin first; login link not used"
            );
            let url = links.take(&origin, &reference).await?;
            let done = script::run(
                controller.slot.clone(),
                LOGIN_NAVIGATE,
                json!({"origin": origin, "url": url}),
                Duration::from_secs(30),
                deepseek_code_toolscript::Cancellation::new(),
            )
            .await;
            if done.is_err() {
                return Err(unknown(
                    session,
                    id,
                    "Sign-in outcome unknown. Do not resubmit the link.".into(),
                ));
            }
            let (_, check) = sign_in_note(&controller, None).await;
            return Ok(Value::String(format!("Login link opened once. {check}")));
        }
        Mode::Vault => {
            let access = vault.as_ref().expect("checked above");
            super::expand_args(&mut args, access)
                .map_err(|e| anyhow::anyhow!("{}", access.redact(&format!("{e:#}"))))?;
        }
        Mode::Plain => {}
    }
    let login_mark = controller.slot.lock().await.as_mut().and_then(|page| {
        page.take_captures();
        if mode == Mode::Vault {
            page.login_mark()
        } else {
            None
        }
    });
    let outcome = script::run(
        controller.slot.clone(),
        &code,
        args,
        timeout,
        deepseek_code_toolscript::Cancellation::new(),
    )
    .await;
    // Either operation releases this controller's profile binding.
    if outcome.as_ref().is_ok_and(|done| done.closed || done.detached_target.is_some()) {
        let _ = controller.has_live_page().await;
    }
    let (notices, final_state, captures) = {
        let mut slot = controller.slot.lock().await;
        match slot.as_mut() {
            Some(page) => {
                let notices = page.take_notices();
                let captures = page.take_captures();
                let final_state = if state && outcome.is_ok() {
                    page.run("getBrowserState", &json!({}), Duration::from_secs(5))
                        .await
                        .ok()
                } else {
                    None
                };
                (notices, final_state, captures)
            }
            None => (Vec::new(), None, Vec::new()),
        }
    };
    if mode == Mode::Vault {
        // The script saw credentials: its result, logs, messages and the
        // page's dialogs could echo them. Only fixed words go back.
        let note = match &outcome {
            Ok(_) => "The result is withheld because args used the Vault.".to_owned(),
            Err(ScriptFailure::Failed { failed_step, .. }) => {
                let step = failed_step
                    .as_ref()
                    .map(|s| {
                        format!(
                            "Step {} failed ({}). ",
                            s["method"].as_str().unwrap_or("?"),
                            s["reason"].as_str().unwrap_or("failed")
                        )
                    })
                    .unwrap_or_default();
                format!("{step}The message is withheld because args used the Vault.")
            }
            Err(ScriptFailure::NotRun(_)) => {
                "The script was not run. The message is withheld because args used the Vault.".to_owned()
            }
            Err(ScriptFailure::OutcomeUnknown { .. }) => {
                return Err(unknown(
                    session,
                    id,
                    "Browser Vault script outcome unknown; do not replay".into(),
                ))
            }
        };
        let ok = outcome.is_ok();
        let mark = login_mark
            .as_ref()
            .filter(|_| matches!(&outcome, Err(ScriptFailure::Failed { .. })));
        let (state, look) = sign_in_note(&controller, mark).await;
        let mut lines = notes;
        if let Err(error) = &outcome {
            let mut diagnostic = match error {
                ScriptFailure::Failed {
                    failed_step: Some(step),
                    ..
                } => step.clone(),
                _ => json!({}),
            };
            let outcome = error.outcome();
            diagnostic["outcome"] = json!(outcome);
            diagnostic["sign_in_state"] = json!(state);
            diagnostic["action_dispatched"] = match outcome {
                "NOT_RUN" | "NOT_DISPATCHED" | "READ_FAILED" | "HUMAN_REQUIRED" => json!(false),
                "FAILED" if diagnostic["failed_step"].is_number() => json!(true),
                _ => Value::Null,
            };
            lines.push(diagnostic.to_string());
        }
        lines.push(format!("{note} {look}"));
        if output == Output::Compact {
            return super::output::finish(root, lines.join("\n"), ok)
                .map(Value::String)
                .map_err(|e| failure(None, e.to_string()));
        }
        return super::output::render(root, &json!({"ok": ok, "msg": lines.join("\n")}))
            .map(Value::String)
            .map_err(|e| failure(None, e.to_string()));
    }
    let mut data = json!({});
    if !notes.is_empty() {
        data["note"] = json!(notes.join(" "));
    }
    if !notices.is_empty() {
        data["notices"] = json!(notices);
    }
    if let Err(failure) = &outcome {
        data["outcome"] = json!(failure.outcome());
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
            if done.detached_target.is_some() {
                data["detached"] = json!("Detached from the browser. The tab was left open.");
            } else if done.closed {
                data["closed"] = json!("Closed the native page.");
            }
            json!({"ok": true, "data": data})
        }
        Err(ScriptFailure::NotRun(message)) => {
            return Err(failure(
                None,
                browser_use_rs::mask_text(&format!("{message}; no script sent")),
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
            let mut reply = json!({"ok": false, "msg": message, "data": data});
            mask(&controller, &mut reply).await;
            let rendered = match output {
                Output::Compact => super::output::finish(root, compact(&reply), true),
                _ => super::output::render(root, &reply),
            };
            let text = match rendered {
                Ok(text) => text,
                Err(error) => error.to_string(),
            };
            return Err(unknown(session, id, text));
        }
    };
    let mut reply = reply;
    mask(&controller, &mut reply).await;
    let rendered = match output {
        Output::Compact => {
            let ok = reply["ok"] == true;
            super::output::finish(root, compact(&reply), ok)
        }
        Output::Normal => {
            if let Some(data) = reply["data"].as_object_mut() {
                data.remove("steps");
            }
            super::output::render(root, &reply)
        }
        Output::Debug => {
            reply["data"]["task_id"] = json!(id);
            if let Some(page) = controller.slot.lock().await.as_mut() {
                reply["data"]["stats"] = json!(page.stats(false));
            }
            super::output::render(root, &reply)
        }
    };
    let text = rendered.map_err(|e| failure(None, e.to_string()))?;
    let images = if attach && reply["ok"] == true { image_blocks(&captures) } else { Vec::new() };
    if images.is_empty() {
        Ok(Value::String(text))
    } else {
        Ok(json!({"content": text, "__browser_images": images}))
    }
}

/// At most this many screenshots of one call are attached, the latest ones.
const MAX_IMAGES: usize = 2;
const MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024;

/// Image blocks for screenshots this host saved during the call. Only paths
/// the page wrapper recorded are read; nothing a script returned counts.
fn image_blocks(captures: &[std::path::PathBuf]) -> Vec<Value> {
    use base64::Engine;
    let skip = captures.len().saturating_sub(MAX_IMAGES);
    captures
        .iter()
        .skip(skip)
        .filter_map(|path| {
            let meta = std::fs::symlink_metadata(path).ok()?;
            if !meta.is_file() || !(1..=MAX_IMAGE_BYTES).contains(&meta.len()) {
                return None;
            }
            let bytes = std::fs::read(path).ok()?;
            let mime = crate::runtime::image_media_type_from_bytes(&bytes)
                .filter(|mime| matches!(*mime, "image/png" | "image/jpeg"))?;
            Some(json!({"type":"image","mimeType":mime,
                "data":base64::engine::general_purpose::STANDARD.encode(&bytes)}))
        })
        .collect()
}

/// The model's view of a call: the result itself, and only what the next
/// step needs besides it. `reply` is already masked.
fn compact(reply: &Value) -> String {
    let data = &reply["data"];
    let mut lines = Vec::<String>::new();
    if let Some(note) = data["note"].as_str() {
        lines.push(note.to_owned());
    }
    for notice in data["notices"].as_array().into_iter().flatten() {
        let kind = notice["kind"].as_str().unwrap_or("notice");
        let detail = notice["detail"].as_str().unwrap_or_default();
        let detail = if kind == "popup" {
            "the page opened a new tab (browserUse.waitForPopup() switches to it)"
        } else {
            detail
        };
        match notice["action"].as_str() {
            Some(action) => lines.push(format!("{kind}: {detail} ({action})")),
            None => lines.push(format!("{kind}: {detail}")),
        }
    }
    if reply["ok"] == true {
        let body = match &data["result"] {
            Value::Null => "OK".to_owned(),
            Value::String(text) if text.is_empty() => "OK · \"\"".to_owned(),
            Value::String(text) => text.clone(),
            other => serde_json::to_string(other).unwrap_or_default(),
        };
        lines.push(body);
        if let Some(note) = data["detached"].as_str().or_else(|| data["closed"].as_str()) {
            lines.push(note.to_owned());
        }
        if let Some(state) = data["state"].as_object() {
            lines.push(format!(
                "Page: \"{}\" {}",
                state.get("title").and_then(Value::as_str).unwrap_or_default(),
                state.get("url").and_then(Value::as_str).unwrap_or_default()
            ));
        }
    } else {
        let outcome = data["outcome"].as_str().unwrap_or("FAILED");
        let message = reply["msg"].as_str().unwrap_or_default();
        // "BrowserError [reason]: text" → "text"; the outcome says the rest.
        let message = message
            .strip_prefix("BrowserError [")
            .and_then(|rest| rest.split_once("]: "))
            .map_or(message, |(_, text)| text);
        let step = data["failedStep"]["method"]
            .as_str()
            .map(|m| format!("{m}: "))
            .unwrap_or_default();
        let reason = data["failedStep"]["reason"]
            .as_str()
            .map(|r| format!(" ({r})"))
            .unwrap_or_default();
        lines.push(format!("{outcome}{reason}: {step}{message}"));
        if outcome == "OUTCOME_UNKNOWN" {
            lines.push("Do not retry. Verify the result on the page first.".into());
        } else if let Some(done) = data["failedStep"]["completed_steps"]
            .as_u64()
            .or_else(|| data["steps"].as_u64())
            .filter(|done| *done > 0)
        {
            // Without this the model cannot tell whether to start over.
            lines.push(format!(
                "{done} page {} before the error. Continue from the page as it is now.",
                if done == 1 { "step ran" } else { "steps ran" }
            ));
        }
    }
    if let Some(logs) = data["logs"].as_array().filter(|l| !l.is_empty()) {
        lines.push("Logs:".into());
        lines.extend(logs.iter().map(|l| format!("  {}", l.as_str().unwrap_or_default())));
    }
    lines.join("\n")
}

/// Every address in a reply as the model may see it, before the reply is
/// shown, saved to a spill file or kept in history. Values the same page may
/// need again become this session's `{browser.env.NAME}` variables.
async fn mask(controller: &session::NativeSession, reply: &mut Value) {
    let slot = controller.slot.lock().await;
    match slot.as_ref() {
        Some(page) => page.mask_value(reply),
        None => mask_value(reply),
    }
}

/// The same without a page: nothing becomes a variable.
fn mask_value(value: &mut Value) {
    match value {
        Value::String(text) => *text = browser_use_rs::mask_text(text),
        Value::Array(items) => items.iter_mut().for_each(mask_value),
        Value::Object(map) => map.values_mut().for_each(mask_value),
        _ => {}
    }
}

/// What the page shows after a sign-in step, in fixed words: whether a
/// person must complete a check, never the URL or page text.
async fn sign_in_note(
    controller: &session::NativeSession,
    mark: Option<&(String, u64)>,
) -> (String, String) {
    let mut slot = controller.slot.lock().await;
    let Some(page) = slot.as_mut() else {
        return ("unknown".into(), "The page is gone.".into());
    };
    // One fixed word from the page's fields and messages, never their text.
    let state = page
        .run("signInState", &json!({}), Duration::from_secs(4))
        .await
        .ok()
        .and_then(|v| v["state"].as_str().map(str::to_owned));
    if let Some(mark) = mark {
        if matches!(
            state.as_deref(),
            Some("account_required" | "credentials_required" | "password_required")
        ) && page.login_rejected_since(mark).await
        {
            return ("authentication_failed".into(), "The site rejected this sign-in (HTTP 403 or 429). Do not retry. Ask the user to handle sign-in in the browser window.".into());
        }
    }
    let note = match state.as_deref() {
        Some("human_verification_required") => "Sign-in state: human_verification_required. Tell the user to complete it in the browser window, then call browserUse.resumeAfterVerification() in a new call.".into(),
        Some("browser_rejected") => "Sign-in state: browser_rejected. Do not retry credentials. Ask the user to sign in manually in a supported regular browser without remote debugging.".into(),
        Some(word) => format!("Sign-in state: {word}."),
        None => "Sign-in state: unknown. Look at the page in a separate call without Vault args.".into(),
    };
    (state.unwrap_or_else(|| "unknown".into()), note)
}

/// The fixed recovery look: the origin of this session's live native page in
/// this process. Never opens a page, never starts Chrome, never runs model code.
pub(crate) async fn check_origin(
    root: &Path,
    session: &str,
    target: &BrowserTarget,
    explicit: bool,
) -> OriginCheck {
    let paths = paths(root, session);
    if target.base != NATIVE_BASE
        || target.session != session
        || session::saved_binding(&paths).ok().flatten() != Some(target.id)
    {
        return OriginCheck::Failed(OriginFailure::Binding);
    }
    let Some(controller) = session::current(&paths) else {
        return OriginCheck::Closed;
    };
    if controller.id != target.id {
        return OriginCheck::Failed(OriginFailure::Binding);
    }
    let Some(_running) = controller.begin() else {
        return OriginCheck::Failed(OriginFailure::Busy);
    };
    if !controller.has_live_page().await {
        return OriginCheck::Closed;
    }
    // The document can be replaced between navigation and this fixed read.
    // Only retry a missing execution context, never the script or navigation.
    let read = async {
        let mut value = controller.origin().await;
        if value == Some(None) {
            tokio::time::sleep(Duration::from_millis(200)).await;
            value = controller.origin().await;
        }
        value
    };
    // Keep the automatic look short. An explicit follow-up can wait for a
    // busy renderer, but must finish before the 30s CDP command deadline.
    let seconds = if explicit { 25 } else { 7 };
    match tokio::time::timeout(Duration::from_secs(seconds), read).await {
        Ok(Some(Some(origin))) => {
            let valid = origin == "null"
                || reqwest::Url::parse(&origin).is_ok_and(|url| {
                    matches!(url.scheme(), "http" | "https")
                        && url.origin().ascii_serialization() == origin
                });
            if valid {
                OriginCheck::Checked
            } else {
                OriginCheck::Failed(OriginFailure::Invalid)
            }
        }
        Ok(None) => OriginCheck::Closed,
        Ok(Some(None)) => OriginCheck::Failed(OriginFailure::Unavailable),
        Err(_) => OriginCheck::Failed(OriginFailure::Timeout(seconds)),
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
        explicit: bool,
    ) -> impl std::future::Future<Output = OriginCheck> + Send + 'a {
        // Type-erased, like the native execute future (see builtins.rs).
        let check: std::pin::Pin<Box<dyn std::future::Future<Output = OriginCheck> + Send + 'a>> =
            Box::pin(async move {
                if let Some(client) = frontend::client(root, session) {
                    return client.check(target, explicit).await;
                }
                check_origin(root, session, target, explicit).await
            });
        check
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_tells_how_many_steps_the_page_already_took() {
        let failed = |data: Value| compact(&json!({"ok": false, "msg": "Error: bad option", "data": data}));
        // The script threw between two actions.
        let thrown = failed(json!({"outcome": "FAILED", "steps": 3}));
        assert!(thrown.starts_with("FAILED: Error: bad option\n3 page steps ran before the error."), "{thrown}");
        let step = json!({"method": "click", "reason": "not_found", "failed_step": 2, "completed_steps": 1});
        let missing = failed(json!({"outcome": "NOT_DISPATCHED", "steps": 2, "failedStep": step}));
        assert!(missing.contains("\n1 page step ran before the error."), "{missing}");
        let first = json!({"method": "click", "reason": "not_found", "failed_step": 1, "completed_steps": 0});
        for data in [
            json!({"outcome": "FAILED", "steps": 0}),
            json!({"outcome": "NOT_DISPATCHED", "steps": 1, "failedStep": first}),
            json!({"outcome": "OUTCOME_UNKNOWN", "steps": 2}),
        ] {
            assert!(!failed(data.clone()).contains("before the error"), "{data}");
        }
    }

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
        assert_eq!(kind_from(None).unwrap(), Kind::Native);
        assert_eq!(kind_from(Some("")).unwrap(), Kind::Native);
        assert_eq!(kind_from(Some(" native ")).unwrap(), Kind::Native);
        let dsb = kind_from(Some("dsb")).unwrap_err().to_string();
        assert!(dsb.contains("no longer supported") && dsb.contains("Unset"), "{dsb}");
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
                "Vault",
            ),
            (
                json!({"code":"return await browserUse.openLoginLink()"}),
                false,
                "openLoginLink",
            ),
            (
                json!({"code":crate::tools::login_links::OPEN,"args":{"origin":"https://a.test","ref":"x"}}),
                false,
                "Protected login links",
            ),
            (
                json!({"code":"await page.click('#a'); await browserUse.saveToVault()"}),
                false,
                "must be the whole script",
            ),
            (
                json!({"code":"await browserUse.start({profile:'a'})"}),
                false,
                "not part of the Browser",
            ),
            (
                json!({"code":"return 1","profile":"../work"}),
                false,
                "A profile name has",
            ),
            (json!({"code":"return 1","session":"../work"}), false, "session"),
            (json!({"code":"return 1","display":"remote:1"}), false, "display"),
            (json!({"code":"return 1","session":"a","profile":"b"}), false, "session"),
            (json!({"code":"return 1","session":"a","display":":1"}), false, "session"),
            (
                json!({"code":"return 1","attach_images":"yes"}),
                false,
                "attach_images",
            ),
            (
                json!({"code":"await page.fill('#p', browserUse.args.p)","args":{"p":"vault://site/password"},"attach_images":true}),
                false,
                "attach_images is not available",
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
            let error = execute(dir.path(), "s1", &input, nested, None).await.unwrap_err();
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

    #[test]
    #[cfg(target_os = "linux")]
    fn desktop_candidate_requires_one_local_desktop_display() {
        let tmp = tempfile::tempdir().unwrap();
        let proc = tmp.path();
        for (id, exe, display) in [
            (1, "shell", ":7"),
            (2, "xfce4-session", "host:8"),
            (3, "gnome-session-binary", ":2"),
            (4, "xfce4-session", ":3"),
        ] {
            let dir = proc.join(id.to_string());
            std::fs::create_dir(&dir).unwrap();
            std::os::unix::fs::symlink(exe, dir.join("exe")).unwrap();
            std::fs::write(
                dir.join("environ"),
                format!("OTHER=value\0DISPLAY={display}\0"),
            )
            .unwrap();
            assert_eq!(desktop_display(proc).as_deref(), (id == 3).then_some(":2"));
        }
    }

    #[test]
    fn status_distinguishes_saved_binding_foreign_owner_and_local_activity() {
        let dir = tempfile::tempdir().unwrap();
        let session = "restart";
        let original = paths(dir.path(), session);
        let controller = session::open(&original, session).unwrap();
        let hint = binding_hint(dir.path(), session);
        assert!(!active(dir.path(), session));

        // A fresh process sees the saved task but has no in-memory controller.
        let restart = tempfile::tempdir().unwrap();
        let saved = paths(restart.path(), session).binding;
        std::fs::create_dir_all(saved.parent().unwrap()).unwrap();
        std::fs::copy(&original.binding, saved).unwrap();
        let resumed = binding_hint(restart.path(), session);
        assert_eq!(resumed, hint);
        let lock = std::fs::File::create(paths(restart.path(), session).lock).unwrap();
        lock.try_lock().unwrap();
        let foreign = binding_hint(restart.path(), session);
        assert!(foreign.contains("another process") && foreign.contains("page: unknown"));
        assert!(!active(restart.path(), session));
        drop(lock);
        assert_eq!(binding_hint(restart.path(), session), hint);

        let _guard = controller.slot.try_lock().unwrap();
        let busy = binding_hint(dir.path(), session);
        assert!(busy.contains("Browser: busy"));
        assert!(active(dir.path(), session));
    }

    #[tokio::test]
    async fn help_and_close_run_without_a_page_and_bind_only_natively() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!binding_hint(dir.path(), "s2").contains("task_id="));
        let text = execute(
            dir.path(),
            "s2",
            &json!({"code":"return browserUse.help()","ensure_page":false}),
            false,
            None,
        )
        .await
        .unwrap();
        let text = text.as_str().unwrap();
        assert!(
            !text.contains("Task binding:") && text.contains("\"backend\":\"native\""),
            "{text}"
        );
        let id = session::task_id("s2");
        assert!(!text.contains(&format!("task_id={id}")));
        assert!(binding_hint(dir.path(), "s2").contains(&format!("task_id={id}")));
        assert!(binding_hint(dir.path(), "s2").contains("Browser: not connected; page: none"));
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
            None,
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("no_page"), "{error:#}");
        assert!(super::super::classify_failure(&error).is_none());
        // The explicit task ID of this session is accepted.
        let closed = execute(dir.path(), "s2", &json!({"code":"await browserUse.close({}); return 'done'","ensure_page":false,"task_id":id.to_string()}), false, None)
            .await
            .unwrap();
        assert!(closed.as_str().unwrap().starts_with("done"));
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
            check_origin(dir.path(), "s3", &target("s3", 1), false).await,
            OriginCheck::Failed(OriginFailure::Binding)
        );
        execute(
            dir.path(),
            "s3",
            &json!({"code":"return 1","ensure_page":false}),
            false,
            None,
        )
        .await
        .unwrap();
        let id = session::task_id("s3");
        // Wrong session, wrong ID, dsb target: no look at all.
        assert_eq!(
            check_origin(dir.path(), "s3", &target("other", id), false).await,
            OriginCheck::Failed(OriginFailure::Binding)
        );
        assert_eq!(
            check_origin(dir.path(), "s3", &target("s3", id + 1), false).await,
            OriginCheck::Failed(OriginFailure::Binding)
        );
        let dsb = BrowserTarget {
            base: "http://127.0.0.1:10049".into(),
            session: "s3".into(),
            id,
        };
        assert_eq!(
            check_origin(dir.path(), "s3", &dsb, false).await,
            OriginCheck::Failed(OriginFailure::Binding)
        );
        // Bound but no live page: closed, and still no page afterwards.
        assert_eq!(
            check_origin(dir.path(), "s3", &target("s3", id), false).await,
            OriginCheck::Closed
        );
        let controller = session::current(&paths(dir.path(), "s3")).unwrap();
        let _running = controller.begin().unwrap();
        assert_eq!(
            check_origin(dir.path(), "s3", &target("s3", id), false).await,
            OriginCheck::Failed(OriginFailure::Busy)
        );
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
            "browserUse.snapshot",
            "browserUse.help(topic)",
            "browserUse.close",
        ] {
            assert!(text.contains(supported), "{supported}");
        }
        assert!(text.contains("Not supported here"));
        let properties = definition.input_schema["properties"].as_object().unwrap();
        assert!(properties.contains_key("profile") && properties.contains_key("attach_images"));
        assert!(properties.contains_key("session") && properties.contains_key("display"));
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
