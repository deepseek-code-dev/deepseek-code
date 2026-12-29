//! `browser-use`: the native Browser as a standalone command for other agents.
//!
//! `serve` keeps one page between scripts (JSON lines on stdin and stdout);
//! `run` executes one script against a browser that is already running and
//! leaves its tab for the next call. Chrome, its arguments and any CDP
//! endpoint come from this command line or the environment, never from a
//! script. Nothing here starts Node.js, Java, Python or dsb.

use anyhow::{bail, ensure, Context, Result};
use browser_use_rs::MAX_UPLOAD_BYTES;
use browser_use_rs::{
    connect::{ALLOW_REMOTE_ENV, ENDPOINT_ENV},
    script::{self, PageSlot, ScriptFailure},
    session,
    Cancellation, ControlledPage, Endpoint, Grants, LaunchOptions, PageSource, TargetChoice,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const USAGE: &str = r#"browser-use: run Browser JavaScript against Chrome over CDP (no Node.js, Java or dsb)

USAGE
  browser-use start [--headless] [--chrome PATH] [--session NAME]
                    [--extension DIR]... [--upload-dir DIR]
  browser-use [run] (-e CODE | --file PATH | --file - | <<'EOF' … EOF) [--arg KEY=VALUE]...
                  [--args JSON] [--session NAME] [--new-tab] [--timeout-ms N] [--state]
  browser-use stop [--session NAME] [--delete-profile]
  browser-use status [--session NAME]
  browser-use serve [--headless] [--chrome PATH] [--endpoint URL [--allow-remote] [--target ID]]
                    [--screenshots DIR] [--upload-dir DIR] [--allow-extension ID]...
                    [--download-dir DIR] [--allow-routes] [--allow-cookies]
  browser-use run (-e CODE | --file PATH | --file -) [--arg KEY=VALUE]... [--args JSON]
                  [--endpoint URL] [--allow-remote] [--target ID | --close-tab]
                  [--timeout-ms N] [--state] [--screenshots DIR]
  browser-use targets [--endpoint URL] [--allow-remote]
  browser-use upload FILE... [--name NAME] [--session NAME]
  browser-use upload --stdin --name NAME | --delete NAME
  browser-use uploads [--session NAME]
  browser-use snapshot [--session NAME] [--output json]
  browser-use profiles | extensions [--session NAME] | doctor [--session NAME]
  browser-use api
  browser-use --version

DEEPSEEK_CODE_BROWSER_ACCESSIBILITY (start and serve, new Chrome only)
  auto (default) forces renderer accessibility for visible Linux windows.
  on/true/1 forces it everywhere; off/false/0 leaves detection to Chrome.
  Visible Linux launches with the flag also opt the child into AT-SPI
  unless ACCESSIBILITY_ENABLED or NO_AT_BRIDGE is already set.
  Neither setting changes a running or attached browser.

OUTPUT (run)
  --output json (default: one JSON line, unchanged for programs) | compact
  (the result alone; a failure as KIND: message) | debug (all of the reply,
  indented). --compact and --json are short forms. serve always speaks JSON
  lines.

start   Starts a Chrome that keeps running after this command exits (managed
        session NAME, default "default"). Shares NAME with dcl Browser at
        ~/.local/state/browsers/profiles/NAME ($XDG_STATE_HOME/browsers/profiles
        or $BROWSER_USE_HOME/profiles when set). Only one browser at a time.
        Prints {"endpoint":…,"pid":…}. If it is already running, reuses it.
        --extension DIR loads that unpacked extension (repeatable) and lets
        scripts open its chrome-extension:// pages; the reply lists the IDs.
        Starting the session again loads the same extensions, and the
        profile keeps their settings (--no-extensions starts without them).
        --upload-dir DIR limits locator.setInputFiles() to files in DIR
        (and the staging area); without it any file may be uploaded except
        keys, credentials, browser profiles and other sensitive files.
        Both hold until `stop`; run and serve also take --upload-dir, and
        --allow-extension ID for an extension already in another browser.
run     Without --endpoint and without DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT,
        runs in the managed session's browser and keeps using the same tab
        on every call (--new-tab for another). One run at a time per session:
        a second concurrent call gets kind "busy". The code comes from -e,
        --file, or stdin (a heredoc), so `browser-use <<'EOF'` is enough.
        An exact repeat of a script whose outcome was unknown is refused.
stop    Ends the managed Chrome; --delete-profile also removes the shared profile.
status  Shows the managed session and whether its Chrome is running.
snapshot  The managed session's page as browserUse.snapshot() sees it.
profiles  Shared profiles, including stopped ones, and whether they are in use.
extensions  The managed browser's extensions and their options/popup pages.
doctor  Chrome, user, display and endpoint checks, and the session's state
        (profile, tab, page title and masked address); exit 1 on a problem.
serve   Reads one JSON request per line on stdin and writes one JSON reply per
        line on stdout, in order. Without --endpoint it launches its own Chrome
        (DEEPSEEK_CODE_BROWSER_CHROME, --chrome or PATH; never as root, never
        with --no-sandbox) on the first request that needs a page and ends it on
        EOF or {"op":"close"}. With --endpoint it opens its own tab in that
        browser (or controls --target) and closes only that tab.
        Request: {"id":1,"code":"return await page.title()","args":{},
                  "timeout_ms":300000,"ensure_page":true,"state":false}
        Reply:   {"id":1,"ok":true,"result":...,"steps":1,"logs":[...]}
                 {"id":1,"ok":false,"kind":"failed"|"outcome_unknown"|"not_run"|"replay_blocked",
                  "error":"...","steps":0}
run --endpoint URL (or DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT)
        One script against a browser someone else runs. Opens a new tab unless --target is
        given and leaves it open; the reply carries its targetId for the next
        call. --close-tab closes a tab this call opened. Exit status: 0 ok,
        1 failed, not run or busy, 3 outcome unknown, 4 human verification
        needed, 2 usage.
upload  Stages files for setInputFiles (like dsb's upload endpoint): prints
        path, relativePath, bytes and sha256; setInputFiles('relativePath')
        finds them. serve takes {"op":"upload","filename":…,"contentBase64":…}
        (or "content"), {"op":"uploads"} and {"op":"deleteUpload","name":…}.
        Files reach a browser on another machine through the page itself.
targets Lists the endpoint's pages and webviews (id, type, title, redacted URL)
        without attaching to any of them.
api     Prints the supported script API.

A non-loopback endpoint also needs --allow-remote (or
DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1): CDP has no authentication.
Only http:// and ws:// endpoints; use an SSH tunnel for a remote machine.
Human checks: when a page asks a person to prove they are human, the
reply's kind is "human_verification" (exit 4). Nothing is clicked or
solved. A person completes it in the visible window; then
`browserUse.resumeAfterVerification({timeout})` waits until it is gone.
If an outcome is unknown, never run the same script again: check the page
(for example `return await page.evaluate(() => location.origin)`) and the
business receipt first. serve refuses an exact replay of an uncertain script.
"#;

const HANDOFF: &str = "A person has to complete this check in the browser window; browser-use never clicks or solves it. A headless browser has no window: run `browser-use stop` and `browser-use start` without --headless, or use your own Chrome with --endpoint. When the person is done, run `return await browserUse.resumeAfterVerification()` and continue.";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_TIMEOUT_MS: u64 = 300_000;
const MAX_TIMEOUT_MS: u64 = 900_000;
const LOST: &str = "The previous page ended (its browser exited, crashed or disconnected); what it showed is gone.";

#[derive(Default)]
struct Options {
    command: String,
    endpoint: Option<String>,
    allow_remote: bool,
    target: Option<String>,
    close_tab: bool,
    headless: bool,
    chrome: Option<PathBuf>,
    screenshots: Option<PathBuf>,
    code: Option<String>,
    file: Option<String>,
    args: serde_json::Map<String, Value>,
    timeout_ms: Option<u64>,
    state: bool,
    session: Option<String>,
    new_tab: bool,
    delete_profile: bool,
    /// `start`: unpacked extension folders to load.
    extensions: Vec<PathBuf>,
    /// IDs of extensions already in the browser whose pages may be opened.
    allow_extensions: Vec<String>,
    upload_dir: Option<PathBuf>,
    /// `upload`: files, or the staged name for --delete.
    positional: Vec<String>,
    name: Option<String>,
    stdin_file: bool,
    delete: bool,
    allow_routes: bool,
    allow_cookies: bool,
    download_dir: Option<PathBuf>,
    /// `run`: how the reply is printed (json, the default, compact or debug).
    output: Option<String>,
    /// `start`: without the extensions of the session's last start.
    no_extensions: bool,
}

fn parse(mut argv: impl Iterator<Item = String>) -> Result<Options> {
    let mut o = Options {
        command: argv.next().unwrap_or_default(),
        ..Options::default()
    };
    let mut pairs = Vec::new();
    while let Some(flag) = argv.next() {
        let mut value = |name: &str| argv.next().with_context(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--endpoint" => o.endpoint = Some(value("--endpoint")?),
            "--allow-remote" => o.allow_remote = true,
            "--target" => o.target = Some(value("--target")?),
            "--close-tab" => o.close_tab = true,
            "--headless" => o.headless = true,
            "--chrome" => o.chrome = Some(value("--chrome")?.into()),
            "--screenshots" => o.screenshots = Some(value("--screenshots")?.into()),
            "-e" | "--eval" => o.code = Some(value("-e")?),
            "--file" => o.file = Some(value("--file")?),
            "--arg" => pairs.push(value("--arg")?),
            "--args" => {
                let parsed: Value = serde_json::from_str(&value("--args")?)
                    .context("--args must be a JSON object")?;
                let Value::Object(map) = parsed else {
                    bail!("--args must be a JSON object")
                };
                o.args.extend(map);
            }
            "--timeout-ms" => {
                o.timeout_ms = Some(
                    value("--timeout-ms")?
                        .parse()
                        .context("--timeout-ms must be a number")?,
                )
            }
            "--state" => o.state = true,
            "--session" => o.session = Some(value("--session")?),
            "--new-tab" => o.new_tab = true,
            "--delete-profile" => o.delete_profile = true,
            "--extension" => o.extensions.push(value("--extension")?.into()),
            "--allow-extension" => {
                let id = value("--allow-extension")?;
                ensure!(
                    browser_use_rs::is_extension_id(&id),
                    "--allow-extension needs a 32-letter extension ID"
                );
                o.allow_extensions.push(id);
            }
            "--upload-dir" => o.upload_dir = Some(value("--upload-dir")?.into()),
            "--name" => o.name = Some(value("--name")?),
            "--allow-routes" => o.allow_routes = true,
            "--allow-cookies" => o.allow_cookies = true,
            "--download-dir" => o.download_dir = Some(value("--download-dir")?.into()),
            "--stdin" => o.stdin_file = true,
            "--output" => {
                let mode = value("--output")?;
                ensure!(matches!(mode.as_str(), "json" | "compact" | "debug"), "--output is json, compact or debug");
                o.output = Some(mode);
            }
            "--compact" => o.output = Some("compact".into()),
            "--no-extensions" => o.no_extensions = true,
            "--json" => o.output = Some("json".into()),
            "--debug" => o.output = Some("debug".into()),
            "--delete" => o.delete = true,
            other if o.command == "upload" && !other.starts_with('-') => {
                o.positional.push(other.to_owned())
            }
            other => bail!("unknown option {other}"),
        }
    }
    for pair in pairs {
        let (key, val) = pair.split_once('=').context("--arg needs KEY=VALUE")?;
        ensure!(!key.is_empty(), "--arg needs KEY=VALUE");
        o.args.insert(key.to_owned(), Value::String(val.to_owned()));
    }
    Ok(o)
}

/// The upload folder the host named: an existing directory, made absolute.
fn upload_dir(dir: Option<&PathBuf>) -> Result<Option<PathBuf>> {
    dir.map(|dir| {
        let real = dir
            .canonicalize()
            .with_context(|| format!("--upload-dir {} does not exist", dir.display()))?;
        ensure!(real.is_dir(), "--upload-dir must be a folder");
        Ok(real)
    })
    .transpose()
}

/// What scripts may do beyond the defaults. `saved` is the managed
/// session's state when the browser is the one `start` launched here.
fn grants(o: &Options, saved: Option<&ManagedState>) -> Result<Grants> {
    let managed = Managed::new(o.session.as_deref())?;
    let mut extensions: Vec<String> = saved.map(|s| s.extensions.clone()).unwrap_or_default();
    extensions.extend(o.allow_extensions.iter().cloned());
    let upload_dir = match upload_dir(o.upload_dir.as_ref())? {
        Some(dir) => Some(dir),
        None => saved.and_then(|s| s.upload_dir.clone()),
    };
    Ok(Grants {
        upload_dir,
        staging_dir: Some(managed.staging().dir),
        protected: managed.protected(),
        uploads_off: false,
        // A browser `start` launched runs on this machine; any other browser
        // gets the files' bytes through the page.
        files_local: saved.is_some(),
        extensions,
        routes: o.allow_routes || saved.is_some_and(|s| s.allow_routes),
        cookies: o.allow_cookies || saved.is_some_and(|s| s.allow_cookies),
        // Downloads go to the session's folder in a browser this command
        // started; another browser's settings change only on request.
        download_dir: match &o.download_dir {
            Some(dir) => Some(dir.clone()),
            None if saved.is_some_and(|s| s.download_dir.is_some()) => {
                saved.and_then(|s| s.download_dir.clone())
            }
            None if saved.is_some() || endpoint(o)?.is_none() => Some(managed.file("-downloads")),
            None => None,
        },
    })
}

fn timeout(ms: Option<u64>) -> Result<Duration> {
    let ms = ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    ensure!(
        (1..=MAX_TIMEOUT_MS).contains(&ms),
        "timeout_ms must be 1..{MAX_TIMEOUT_MS}"
    );
    Ok(Duration::from_millis(ms))
}

/// The endpoint from the command line, else from the environment.
fn endpoint(o: &Options) -> Result<Option<Endpoint>> {
    let allow = o.allow_remote || std::env::var(ALLOW_REMOTE_ENV).is_ok_and(|v| v == "1");
    match o.endpoint.as_deref() {
        Some(text) => Ok(Some(Endpoint::parse(text, allow)?)),
        None => match std::env::var(ENDPOINT_ENV) {
            Ok(text) if !text.trim().is_empty() => Ok(Some(Endpoint::parse(&text, allow)?)),
            _ => Ok(None),
        },
    }
}

fn screenshots(o: &Options) -> Result<PathBuf> {
    let dir = match &o.screenshots {
        Some(dir) => dir.clone(),
        None => std::env::temp_dir().join(format!("browser-use-{}", std::process::id())),
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    Ok(dir)
}

/// One page between scripts, and the guard against replaying an uncertain one.
struct Host {
    slot: PageSlot,
    source: PageSource,
    screenshots: PathBuf,
    uncertain: Option<[u8; 32]>,
    lost: bool,
    /// The browser came from `browser-use start`: refuse downloads while connected.
    managed: bool,
    grants: Grants,
    /// The managed Chrome runs extensions (`start --extension`).
    extensions_on: bool,
    _profile: Option<tempfile::TempDir>,
}

impl Host {
    async fn has_live_page(&mut self) -> bool {
        let mut slot = self.slot.lock().await;
        if let Some(page) = slot.as_mut() {
            if page.alive() {
                return true;
            }
            slot.take().unwrap().close().await;
            self.lost = true;
        }
        false
    }

    async fn execute(&mut self, request: &Value) -> Value {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let reply = |mut body: Value| {
            body["id"] = id.clone();
            body
        };
        let refuse = |kind: &str, error: String| {
            reply(json!({"ok": false, "kind": kind, "error": error, "steps": 0}))
        };
        let Some(code) = request.get("code").and_then(Value::as_str) else {
            return refuse("not_run", "expected {\"code\": string}".into());
        };
        let args = request.get("args").cloned().unwrap_or_else(|| json!({}));
        if !args.is_object() {
            return refuse("not_run", "args must be an object".into());
        }
        let timeout = match timeout(request.get("timeout_ms").and_then(Value::as_u64)) {
            Ok(t) => t,
            Err(e) => return refuse("not_run", e.to_string()),
        };
        let ensure_page = request
            .get("ensure_page")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let want_state = request
            .get("state")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let fingerprint: [u8; 32] = Sha256::new()
            .chain_update(code.as_bytes())
            .chain_update([0])
            .chain_update(args.to_string().as_bytes())
            .finalize()
            .into();
        if self.uncertain == Some(fingerprint) {
            return refuse(
                "replay_blocked",
                "This exact script had an unknown outcome and is not run again. Check the page and the business receipt with a different, read-only script first.".into(),
            );
        }
        let mut notes = Vec::new();
        if !self.has_live_page().await && ensure_page {
            match ControlledPage::open(&self.source, self.screenshots.clone()).await {
                Ok(mut page) => {
                    page.set_grants(self.grants.clone());
                    if self.extensions_on {
                        page.set_extensions_on();
                    }
                    if let Some(dir) = &self.grants.download_dir {
                        if let Err(e) = page.enable_downloads(dir).await {
                            page.detach().await;
                            return refuse("not_run", format!("{e}; no script sent"));
                        }
                    } else if self.managed {
                        if let Err(e) = page.deny_downloads().await {
                            page.detach().await;
                            return refuse("not_run", format!("{e}; no script sent"));
                        }
                    }
                    *self.slot.lock().await = Some(page);
                    if std::mem::take(&mut self.lost) {
                        notes.push(format!("{LOST} A new page was opened."));
                    }
                }
                Err(e) => return refuse("not_run", format!("{e:#}; no script sent")),
            }
        } else if std::mem::take(&mut self.lost) {
            notes.push(LOST.to_owned());
        }
        let outcome =
            script::run(self.slot.clone(), code, args, timeout, Cancellation::new()).await;
        let (notices, state) = {
            let mut slot = self.slot.lock().await;
            match slot.as_mut() {
                Some(page) => {
                    let notices = page.take_notices();
                    let state = if want_state && outcome.is_ok() {
                        page.run("getBrowserState", &json!({}), Duration::from_secs(5))
                            .await
                            .ok()
                    } else {
                        None
                    };
                    (notices, state)
                }
                None => (Vec::new(), None),
            }
        };
        let lines = |logs: &str| logs.lines().map(str::to_owned).collect::<Vec<_>>();
        let mut body = match outcome {
            Ok(done) => {
                self.uncertain = None;
                let mut body = json!({"ok": true, "result": done.result, "steps": done.steps});
                if !done.logs.is_empty() {
                    body["logs"] = json!(lines(&done.logs));
                }
                if let Some(state) = state {
                    body["state"] = state;
                }
                if done.closed {
                    body["closed"] = json!(true);
                }
                body
            }
            Err(ScriptFailure::NotRun(message)) => {
                json!({"ok": false, "kind": "not_run", "error": message, "steps": 0})
            }
            Err(ScriptFailure::Failed {
                message,
                steps,
                logs,
                failed_step,
            }) => {
                self.uncertain = None;
                let human = failed_step
                    .as_ref()
                    .is_some_and(|step| step["reason"] == "human_verification");
                let kind = if human {
                    "human_verification"
                } else {
                    "failed"
                };
                let mut body = json!({"ok": false, "kind": kind, "error": message, "steps": steps});
                if human {
                    body["handoff"] = json!(HANDOFF);
                }
                if let Some(step) = failed_step {
                    body["failedStep"] = step;
                }
                if !logs.is_empty() {
                    body["logs"] = json!(lines(&logs));
                }
                body
            }
            Err(ScriptFailure::OutcomeUnknown {
                message,
                steps,
                logs,
            }) => {
                self.uncertain = Some(fingerprint);
                let mut body = json!({"ok": false, "kind": "outcome_unknown", "error": message, "steps": steps,
                    "check": "Do not run this script again. Check the page and the business receipt first."});
                if !logs.is_empty() {
                    body["logs"] = json!(lines(&logs));
                }
                body
            }
        };
        if !notes.is_empty() {
            body["note"] = json!(notes.join(" "));
        }
        if !notices.is_empty() {
            body["notices"] = json!(notices);
        }
        // Addresses keep their business parameters and lose credentials;
        // values the same page may need again become `{browser.env.NAME}`.
        match self.slot.lock().await.as_ref() {
            Some(page) => {
                page.mask_value(&mut body);
                if let Some(target) = page.target_id() {
                    body["targetId"] = json!(target);
                }
            }
            None => mask_all(&mut body),
        }
        reply(body)
    }

    async fn close(&mut self, keep_tab: bool) {
        if let Some(page) = self.slot.lock().await.take() {
            if keep_tab {
                page.detach().await;
            } else {
                page.close().await;
            }
        }
    }
}

fn host(o: &Options) -> Result<Host> {
    let screenshots = screenshots(o)?;
    ensure!(
        o.extensions.is_empty() || o.command == "start",
        "--extension is for `browser-use start`; for another browser use --allow-extension ID"
    );
    let (source, profile) = match endpoint(o)? {
        Some(endpoint) => {
            let target = match &o.target {
                Some(id) => TargetChoice::Existing(id.clone()),
                None => TargetChoice::NewTab,
            };
            (
                PageSource::Attach {
                    endpoint,
                    target,
                    timeout: CONNECT_TIMEOUT,
                },
                None,
            )
        }
        None => {
            ensure!(o.target.is_none(), "--target needs --endpoint");
            let mut options = LaunchOptions::discover()?;
            if let Some(path) = &o.chrome {
                ensure!(
                    path.is_absolute() && path.is_file(),
                    "--chrome must be an absolute path to the Chrome executable"
                );
                options.executable = path.clone();
            }
            options.headless = o.headless;
            if !options.headless {
                ensure!(
                    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some(),
                    "No display for a visible Chrome: set DISPLAY or WAYLAND_DISPLAY, or pass --headless"
                );
            }
            let dir = tempfile::Builder::new()
                .prefix("browser-use-profile-")
                .tempdir()?;
            let profile = dir.path().join("profile");
            (PageSource::Launch { options, profile }, Some(dir))
        }
    };
    Ok(Host {
        slot: Arc::new(tokio::sync::Mutex::new(None)),
        source,
        screenshots,
        uncertain: None,
        lost: false,
        managed: false,
        grants: grants(o, None)?,
        extensions_on: !o.allow_extensions.is_empty(),
        _profile: profile,
    })
}

async fn serve(o: Options) -> Result<i32> {
    let mut host = host(&o)?;
    let mut out = tokio::io::stdout();
    let ready = json!({"event": "ready", "version": env!("CARGO_PKG_VERSION")});
    out.write_all(format!("{ready}\n").as_bytes()).await?;
    out.flush().await?;
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(request) if request.get("op").and_then(Value::as_str) == Some("close") => {
                host.close(false).await;
                let reply = json!({"id": request.get("id").cloned().unwrap_or(Value::Null), "ok": true, "closed": true});
                out.write_all(format!("{reply}\n").as_bytes()).await?;
                out.flush().await?;
                return Ok(0);
            }
            Ok(request)
                if matches!(
                    request.get("op").and_then(Value::as_str),
                    Some("upload" | "uploads" | "deleteUpload")
                ) =>
            {
                staging_request(&o, &request)
            }
            Ok(request) if request.is_object() => host.execute(&request).await,
            _ => {
                json!({"id": null, "ok": false, "kind": "not_run", "error": "each line must be one JSON object", "steps": 0})
            }
        };
        out.write_all(format!("{reply}\n").as_bytes()).await?;
        out.flush().await?;
    }
    host.close(false).await;
    Ok(0)
}

fn read_code(o: &Options) -> Result<String> {
    use std::io::IsTerminal;
    Ok(match (&o.code, o.file.as_deref()) {
        (Some(code), None) => code.clone(),
        (None, Some(path)) if path != "-" => {
            std::fs::read_to_string(path).with_context(|| format!("cannot read {path}"))?
        }
        (None, Some(_)) | (None, None) if o.file.is_some() || !std::io::stdin().is_terminal() => {
            let mut code = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut code)?;
            code
        }
        _ => bail!("pass exactly one of -e CODE, --file PATH, or the code on stdin"),
    })
}

/// Prints a `run` reply: one JSON line by default (unchanged for programs),
/// the result alone with `--output compact`, everything with `debug`.
fn print_reply(o: &Options, reply: &Value) {
    match o.output.as_deref() {
        Some("compact") => print!("{}", compact(reply)),
        Some("debug") => println!("{}", serde_json::to_string_pretty(reply).unwrap_or_default()),
        _ => println!("{reply}"),
    }
}

/// The result, or what failed and whether anything was sent; logs and
/// notices after it, one per line.
fn compact(reply: &Value) -> String {
    let mut out = String::new();
    if reply["ok"] == true {
        match &reply["result"] {
            Value::Null => out.push_str("OK"),
            Value::String(text) => out.push_str(text),
            other => out.push_str(&other.to_string()),
        }
    } else {
        let kind = reply["kind"].as_str().unwrap_or("failed").to_ascii_uppercase();
        out.push_str(&format!("{kind}: {}", reply["error"].as_str().unwrap_or("failed")));
        if kind == "OUTCOME_UNKNOWN" {
            out.push_str("\nDo not retry. Verify the result on the page first.");
        }
    }
    out.push('\n');
    for line in reply["logs"].as_array().into_iter().flatten() {
        out.push_str(&format!("log: {}\n", line.as_str().map_or_else(|| line.to_string(), str::to_owned)));
    }
    for note in reply["notices"].as_array().into_iter().flatten() {
        let text = note["detail"].as_str().map_or_else(|| note.to_string(), str::to_owned);
        out.push_str(&format!("note: {text}\n"));
    }
    out
}

fn exit_code(reply: &Value) -> i32 {
    match reply["kind"].as_str() {
        None => 0,
        Some("outcome_unknown") => 3,
        Some("human_verification") => 4,
        Some(_) => 1,
    }
}

async fn run(mut o: Options) -> Result<i32> {
    let code = read_code(&o)?;
    ensure!(
        !(o.close_tab && o.target.is_some()),
        "--close-tab only closes a tab this call opened"
    );
    ensure!(
        !(o.new_tab && o.target.is_some()),
        "--new-tab and --target exclude each other"
    );
    let request = json!({"code": code, "args": Value::Object(o.args.clone()), "timeout_ms": timeout(o.timeout_ms)?.as_millis() as u64, "state": o.state});
    // A browser someone else runs.
    if endpoint(&o)?.is_some() {
        ensure!(
            o.session.is_none(),
            "--session is for the managed browser; drop --endpoint"
        );
        let mut host = host(&o)?;
        let mut reply = host.execute(&request).await;
        if let Value::Object(map) = &mut reply {
            map.remove("id");
        }
        host.close(!o.close_tab).await;
        if o.close_tab {
            if let Value::Object(map) = &mut reply {
                map.remove("targetId");
            }
        }
        print_reply(&o, &reply);
        return Ok(exit_code(&reply));
    }
    // The managed browser from `browser-use start`.
    let managed = Managed::new(o.session.as_deref())?;
    let Some(_lock) = managed.try_lock()? else {
        let reply = json!({"ok": false, "kind": "busy", "error": "Another browser-use run of this session is in progress; no script sent", "steps": 0});
        print_reply(&o, &reply);
        return Ok(1);
    };
    let mut state = managed.load()?.with_context(|| {
        format!(
            "No browser for session {:?}: run `browser-use start` first, or pass --endpoint",
            managed.name
        )
    })?;
    ensure!(
        managed.running(&state),
        "The managed Chrome of session {:?} is not running: run `browser-use start`",
        managed.name
    );
    o.endpoint = Some(state.endpoint.clone());
    if o.screenshots.is_none() {
        o.screenshots = Some(managed.screenshots());
    }
    if o.target.is_none() && !o.new_tab {
        // The session's tab when it still exists; otherwise the blank page the
        // managed Chrome opened at start; otherwise a new tab.
        let endpoint = endpoint(&o)?.context("endpoint")?;
        let pages = endpoint.pages(CONNECT_TIMEOUT).await?;
        let pages = pages.as_array().cloned().unwrap_or_default();
        o.target = match &state.target_id {
            Some(id) if pages.iter().any(|p| p["targetId"] == id.as_str()) => Some(id.clone()),
            _ if state.target_id.is_none() => pages
                .iter()
                .find(|p| p["type"] == "page" && matches!(p["url"].as_str(), Some("about:blank" | "about:")))
                .and_then(|p| p["targetId"].as_str().map(str::to_owned)),
            _ => None,
        };
    }
    let mut host = host(&o)?;
    host.uncertain = state.uncertain;
    host.managed = true;
    host.grants = grants(&o, Some(&state))?;
    host.extensions_on = !state.extensions.is_empty();
    let mut reply = host.execute(&request).await;
    if let Value::Object(map) = &mut reply {
        map.remove("id");
    }
    let closed = reply["closed"] == true;
    host.close(!o.close_tab).await;
    state.uncertain = host.uncertain;
    if o.close_tab || closed {
        state.target_id = None;
        if let Value::Object(map) = &mut reply {
            map.remove("targetId");
        }
    } else if let Some(id) = reply["targetId"].as_str() {
        state.target_id = Some(id.to_owned());
    }
    managed.save(&state)?;
    print_reply(&o, &reply);
    Ok(exit_code(&reply))
}

/// What `browser-use start` records for a session.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
struct ManagedState {
    pid: u32,
    endpoint: String,
    profile: PathBuf,
    headless: bool,
    #[serde(default, rename = "targetId")]
    target_id: Option<String>,
    #[serde(default)]
    uncertain: Option<[u8; 32]>,
    /// IDs of the extensions `start --extension` loaded.
    #[serde(default)]
    extensions: Vec<String>,
    /// Their folders: loaded again when the session's Chrome starts again,
    /// so the profile keeps its extensions and their settings.
    #[serde(default, rename = "extensionDirs")]
    extension_dirs: Vec<PathBuf>,
    #[serde(default, rename = "uploadDir")]
    upload_dir: Option<PathBuf>,
    #[serde(default, rename = "allowRoutes")]
    allow_routes: bool,
    #[serde(default, rename = "allowCookies")]
    allow_cookies: bool,
    #[serde(default, rename = "downloadDir")]
    download_dir: Option<PathBuf>,
}

/// A named managed session's files.
struct Managed {
    name: String,
    dir: PathBuf,
    profiles: PathBuf,
}

impl Managed {
    fn new(name: Option<&str>) -> Result<Self> {
        let name = name.unwrap_or("default");
        ensure!(
            session::valid_session_name(name),
            "--session must be 1-64 letters, digits, - or _"
        );
        let dir = match std::env::var_os("BROWSER_USE_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
                Some(dir) => PathBuf::from(dir).join("browser-use"),
                None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?)
                    .join(".local/state/browser-use"),
            },
        };
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            name: name.to_owned(),
            dir,
            profiles: session::shared_profiles_dir().context("No home for browser profiles")?,
        })
    }

    fn file(&self, suffix: &str) -> PathBuf {
        self.dir.join(format!("{}{suffix}", self.name))
    }

    fn screenshots(&self) -> PathBuf {
        self.file("-screenshots")
    }

    /// Files staged with `browser-use upload` for this session.
    fn staging(&self) -> browser_use_rs::Staging {
        browser_use_rs::Staging {
            dir: self.file("-uploads"),
        }
    }

    /// Protect both the shared root and any pre-migration CLI profiles.
    fn protected(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.to_string_lossy().ends_with("-profile"))
            .chain(std::iter::once(
                self.profiles
                    .canonicalize()
                    .unwrap_or_else(|_| self.profiles.clone()),
            ))
            .collect()
    }

    /// One command at a time per session; released by the OS on exit.
    fn try_lock(&self) -> Result<Option<std::fs::File>> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.file(".lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    fn wait_lock(&self) -> Result<std::fs::File> {
        for _ in 0..600 {
            if let Some(lock) = self.try_lock()? {
                return Ok(lock);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bail!("session {:?} stayed busy for a minute", self.name)
    }

    fn load(&self) -> Result<Option<ManagedState>> {
        match std::fs::read(self.file(".json")) {
            Ok(bytes) => Ok(Some(
                serde_json::from_slice(&bytes).context("unreadable session state")?,
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self, state: &ManagedState) -> Result<()> {
        let path = self.file(".json");
        let temp = self.file(".json.tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(state)?)?;
        std::fs::rename(&temp, &path)?;
        Ok(())
    }

    fn running(&self, state: &ManagedState) -> bool {
        browser_use_rs::chrome::is_detached_chrome(state.pid, &state.profile)
    }
}

async fn start(o: Options) -> Result<i32> {
    ensure!(
        o.endpoint.is_none() && o.target.is_none(),
        "start launches its own Chrome; use run --endpoint for another browser"
    );
    let managed = Managed::new(o.session.as_deref())?;
    let _lock = managed.wait_lock()?;
    let upload = upload_dir(o.upload_dir.as_ref())?;
    let mut o = o;
    if let Some(state) = managed.load()? {
        if managed.running(&state) {
            ensure!(
                o.extensions.is_empty() && upload.is_none(),
                "session {:?} is already running: `browser-use stop` it first to change its extensions or upload folder",
                managed.name
            );
            let reply = json!({"ok": true, "started": false, "session": managed.name, "endpoint": state.endpoint, "pid": state.pid, "headless": state.headless});
            println!("{reply}");
            return Ok(0);
        }
    }
    let _profile_lock = session::lock_profile(&managed.profiles, &managed.name)?;
    // Started again: the extensions it had come back with their settings
    // (`--no-extensions` starts without them; the profile keeps them).
    let remembered = managed.file(".extensions");
    if o.no_extensions {
        let _ = std::fs::remove_file(&remembered);
    } else if o.extensions.is_empty() {
        if let Ok(bytes) = std::fs::read(&remembered) {
            o.extensions = serde_json::from_slice(&bytes).unwrap_or_default();
        }
    }
    let o = o;
    let mut options = LaunchOptions::discover()?;
    if let Some(path) = &o.chrome {
        ensure!(
            path.is_absolute() && path.is_file(),
            "--chrome must be an absolute path to the Chrome executable"
        );
        options.executable = path.clone();
    }
    if !o.headless {
        ensure!(
            std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some(),
            "No display for a visible Chrome: set DISPLAY or WAYLAND_DISPLAY, or pass --headless"
        );
    }
    let profile = managed.profiles.join(&managed.name);
    let (pid, ws) = browser_use_rs::chrome::launch_detached(
        &options.executable,
        o.headless,
        &profile,
        !o.extensions.is_empty(),
        CONNECT_TIMEOUT,
    )?;
    let mut loaded = Vec::new();
    for dir in &o.extensions {
        match browser_use_rs::load_extension(&ws, dir).await {
            Ok(id) => loaded.push(id),
            Err(e) => {
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    browser_use_rs::close_browser(&ws),
                )
                .await;
                browser_use_rs::chrome::stop_detached(pid, &profile);
                return Err(e);
            }
        }
    }
    let port = ws
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split('/').next())
        .context("unexpected DevTools address")?;
    let state = ManagedState {
        pid,
        endpoint: format!("http://127.0.0.1:{port}"),
        profile,
        headless: o.headless,
        target_id: None,
        uncertain: None,
        extensions: loaded,
        extension_dirs: o.extensions.iter().filter_map(|d| d.canonicalize().ok()).collect(),
        upload_dir: upload,
        allow_routes: o.allow_routes,
        allow_cookies: o.allow_cookies,
        download_dir: o.download_dir.clone(),
    };
    managed.save(&state)?;
    if !state.extension_dirs.is_empty() {
        std::fs::write(&remembered, serde_json::to_vec(&state.extension_dirs)?)?;
    }
    let mut reply = json!({"ok": true, "started": true, "session": managed.name, "endpoint": state.endpoint, "pid": pid, "headless": o.headless});
    if !state.extensions.is_empty() {
        reply["extensions"] = json!(state.extensions);
    }
    if state.upload_dir.is_some() {
        reply["uploadDir"] = json!(true);
    }
    if o.allow_routes {
        reply["routes"] = json!(true);
    }
    if o.allow_cookies {
        reply["cookies"] = json!(true);
    }
    println!("{reply}");
    Ok(0)
}

async fn stop(o: Options) -> Result<i32> {
    let managed = Managed::new(o.session.as_deref())?;
    let _lock = managed.wait_lock()?;
    let state = managed.load()?;
    let was_running = state.as_ref().is_some_and(|s| managed.running(s));
    if let Some(state) = state.as_ref().filter(|s| managed.running(s)) {
        // A clean quit first, so cookies and storage reach the profile.
        if let Ok(endpoint) = Endpoint::parse(&state.endpoint, false) {
            if let Ok(ws) = endpoint.websocket(Duration::from_secs(5)).await {
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    browser_use_rs::close_browser(&ws),
                )
                .await;
            }
        }
        for _ in 0..100 {
            if !managed.running(state) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        browser_use_rs::chrome::stop_detached(state.pid, &state.profile);
    }
    let _ = std::fs::remove_file(managed.file(".json"));
    if o.delete_profile {
        if managed.profiles.join(&managed.name).try_exists()? {
            session::delete_profile_in(&managed.profiles, &managed.name)?;
        }
        let _ = std::fs::remove_file(managed.file(".extensions"));
    }
    let reply = json!({"ok": true, "session": managed.name, "stopped": was_running, "profileDeleted": o.delete_profile});
    println!("{reply}");
    Ok(0)
}

async fn status(o: Options) -> Result<i32> {
    let managed = Managed::new(o.session.as_deref())?;
    let reply = match managed.load()? {
        Some(state) => {
            json!({"session": managed.name, "running": managed.running(&state), "endpoint": state.endpoint, "pid": state.pid, "headless": state.headless, "targetId": state.target_id, "uncertain": state.uncertain.is_some(), "extensions": state.extensions, "uploadDir": state.upload_dir.is_some(), "routes": state.allow_routes, "cookies": state.allow_cookies})
        }
        None => json!({"session": managed.name, "running": false}),
    };
    println!("{reply}");
    Ok(0)
}

/// `stop` removes the CLI session JSON, not the shared profile directory.
fn profiles(o: Options) -> Result<i32> {
    let home = Managed::new(None)?;
    let mut list = Vec::new();
    for info in session::list_profiles_in(&home.profiles) {
        let managed = Managed::new(Some(&info.name))?;
        let profile = home.profiles.join(&info.name);
        let state = managed
            .load()?
            .filter(|s| s.profile == profile && managed.running(s));
        list.push(json!({
            "session": info.name, "profile": profile, "running": state.is_some(),
            "in_use": info.in_use || state.is_some(),
            "headless": state.as_ref().map(|s| s.headless),
            "extensions": state.as_ref().map_or(0, |s| s.extensions.len()),
        }));
    }
    if o.output.as_deref() == Some("compact") {
        for p in &list {
            let status = if p["running"] == true {
                "running"
            } else if p["in_use"] == true {
                "in use"
            } else {
                "stopped"
            };
            println!(
                "{:<20}{:<10}{}",
                p["session"].as_str().unwrap_or_default(),
                status,
                p["profile"].as_str().unwrap_or_default()
            );
        }
    } else {
        println!("{}", json!({"ok": true, "profiles": list}));
    }
    Ok(0)
}

/// `browser-use extensions`: the extensions of the managed session's
/// browser, with their options and popup pages.
async fn extensions(o: Options) -> Result<i32> {
    let managed = Managed::new(o.session.as_deref())?;
    let state = managed
        .load()?
        .filter(|s| managed.running(s))
        .with_context(|| format!("The managed Chrome of session {:?} is not running: run `browser-use start`", managed.name))?;
    let endpoint = Endpoint::parse(&state.endpoint, false)?;
    let ws = endpoint.websocket(CONNECT_TIMEOUT).await?;
    let list = if state.extensions.is_empty() && state.extension_dirs.is_empty() {
        Vec::new()
    } else {
        browser_use_rs::list_extensions(&ws).await?
    };
    println!("{}", json!({"ok": true, "session": managed.name, "extensions": list}));
    Ok(0)
}

/// `browser-use doctor`: whether this machine can run the browser, and the
/// state of the managed sessions. No page contents, cookies or full
/// addresses.
async fn doctor(o: Options) -> Result<i32> {
    let mut checks = Vec::new();
    let mut ok = true;
    let chrome = match &o.chrome {
        Some(path) => Ok(path.clone()),
        None => LaunchOptions::discover().map(|l| l.executable),
    };
    match &chrome {
        Ok(path) => {
            let version = std::process::Command::new(path)
                .arg("--version")
                .output()
                .ok()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
                .filter(|v| !v.is_empty());
            checks.push(json!({"check": "chrome", "ok": true, "path": path, "version": version}));
        }
        Err(e) => {
            ok = false;
            checks.push(json!({"check": "chrome", "ok": false, "error": format!("{e:#}"), "fix": "install Chrome or Chromium, or set DEEPSEEK_CODE_BROWSER_CHROME to its path"}));
        }
    }
    #[cfg(unix)]
    {
        let root = unsafe { libc::geteuid() } == 0;
        if root {
            ok = false;
        }
        checks.push(json!({"check": "user", "ok": !root, "note": if root { "Chrome is never started as root (its sandbox stays on); run as an ordinary user" } else { "ordinary user; Chrome's sandbox stays on" }}));
    }
    let display = std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    checks.push(json!({"check": "display", "ok": true, "visible": display, "note": if display { "a visible Chrome can start" } else { "no display: use --headless" }}));
    match endpoint(&o) {
        Ok(Some(endpoint)) => {
            let reach = endpoint.pages(CONNECT_TIMEOUT).await;
            if reach.is_err() {
                ok = false;
            }
            checks.push(json!({"check": "endpoint", "ok": reach.is_ok(), "endpoint": endpoint.display(), "pages": reach.as_ref().ok().and_then(|p| p.as_array().map(Vec::len)), "error": reach.err().map(|e| format!("{e:#}"))}));
        }
        Ok(None) => {}
        Err(e) => {
            ok = false;
            checks.push(json!({"check": "endpoint", "ok": false, "error": format!("{e:#}")}));
        }
    }
    let managed = Managed::new(o.session.as_deref())?;
    let session = match managed.load()? {
        Some(state) => {
            let running = managed.running(&state);
            let mut info = json!({"session": managed.name, "running": running, "profile": state.profile, "owner": "started by browser-use start", "headless": state.headless, "targetId": state.target_id, "extensions": state.extensions.len(), "uncertain": state.uncertain.is_some()});
            if running {
                match Endpoint::parse(&state.endpoint, false)?.pages(CONNECT_TIMEOUT).await {
                    Ok(pages) => {
                        let current = pages.as_array().into_iter().flatten().find(|p| state.target_id.as_deref().is_some_and(|id| p["targetId"] == id)).cloned();
                        info["tabs"] = json!(pages.as_array().map_or(0, Vec::len));
                        info["page"] = current.map_or(Value::Null, |p| json!({"title": p["title"], "url": p["url"]}));
                    }
                    Err(e) => {
                        ok = false;
                        info["error"] = json!(format!("{e:#}"));
                    }
                }
            }
            info
        }
        None => json!({"session": managed.name, "running": false, "note": "`browser-use start` starts it"}),
    };
    let reply = json!({"ok": ok, "checks": checks, "session": session, "stateDir": managed.dir});
    if o.output.as_deref() == Some("compact") {
        for c in &checks {
            println!("{:<10}{}", c["check"].as_str().unwrap_or_default(), if c["ok"] == true { "ok" } else { "PROBLEM" });
        }
        println!("session   {}", if session["running"] == true { "running" } else { "stopped" });
    } else {
        println!("{reply}");
    }
    Ok(if ok { 0 } else { 1 })
}

async fn targets(mut o: Options) -> Result<i32> {
    if endpoint(&o)?.is_none() {
        let managed = Managed::new(o.session.as_deref())?;
        if let Some(state) = managed.load()?.filter(|s| managed.running(s)) {
            o.endpoint = Some(state.endpoint);
        }
    }
    let endpoint = endpoint(&o)?.with_context(|| {
        format!("targets needs --endpoint, {ENDPOINT_ENV} or a browser from `browser-use start`")
    })?;
    println!("{}", endpoint.pages(CONNECT_TIMEOUT).await?);
    Ok(0)
}

/// `browser-use upload FILE…`, `--stdin --name NAME`, `--delete NAME`, and
/// `browser-use uploads`: the staging area, like dsb's upload endpoint.
fn upload(o: Options) -> Result<i32> {
    let managed = Managed::new(o.session.as_deref())?;
    let staging = managed.staging();
    let reply = if o.command == "uploads" {
        json!({"ok": true, "files": staging.list()?})
    } else if o.delete {
        let name = o
            .name
            .as_deref()
            .or(o.positional.first().map(String::as_str))
            .context("--delete needs the staged file name")?;
        json!({"ok": true, "deleted": staging.delete(name)?})
    } else if o.stdin_file {
        let name = o.name.as_deref().context("--stdin needs --name")?;
        let mut data = Vec::new();
        std::io::stdin()
            .take(MAX_UPLOAD_BYTES + 1)
            .read_to_end(&mut data)?;
        json!({"ok": true, "files": [staging.save(name, &data)?]})
    } else {
        ensure!(!o.positional.is_empty(), "upload needs one or more files");
        ensure!(
            o.name.is_none() || o.positional.len() == 1,
            "--name renames one file only"
        );
        let protected = managed.protected();
        let files: Vec<Value> = o
            .positional
            .iter()
            .map(|f| staging.copy_in(Path::new(f), o.name.as_deref(), &protected))
            .collect::<Result<_>>()?;
        json!({"ok": true, "files": files})
    };
    println!("{reply}");
    Ok(0)
}

/// serve's staging requests: {"op":"upload","filename":…,"contentBase64"|"content":…},
/// {"op":"uploads"} and {"op":"deleteUpload","name":…}.
fn staging_request(o: &Options, request: &Value) -> Value {
    use base64::Engine;
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let answer = || -> Result<Value> {
        let staging = Managed::new(o.session.as_deref())?.staging();
        Ok(match request["op"].as_str() {
            Some("uploads") => json!({"files": staging.list()?}),
            Some("deleteUpload") => {
                let name = request["name"]
                    .as_str()
                    .context("deleteUpload needs name")?;
                json!({"deleted": staging.delete(name)?})
            }
            _ => {
                let name = request["filename"]
                    .as_str()
                    .context("upload needs filename")?;
                let data = match (
                    request["contentBase64"].as_str(),
                    request["content"].as_str(),
                ) {
                    (Some(b64), _) => base64::engine::general_purpose::STANDARD
                        .decode(b64.split_whitespace().collect::<String>())
                        .context("contentBase64 is not Base64")?,
                    (None, Some(text)) => text.as_bytes().to_vec(),
                    _ => bail!("upload needs contentBase64 or content"),
                };
                staging.save(name, &data)?
            }
        })
    };
    match answer() {
        Ok(mut body) => {
            body["ok"] = json!(true);
            body["id"] = id;
            body
        }
        Err(e) => {
            json!({"id": id, "ok": false, "kind": "not_run", "error": format!("{e:#}"), "steps": 0})
        }
    }
}

/// Masks every address in a reply when no page owns the variables.
fn mask_all(value: &mut Value) {
    match value {
        Value::String(text) => *text = browser_use_rs::mask_text(text),
        Value::Array(items) => items.iter_mut().for_each(mask_all),
        Value::Object(map) => map.values_mut().for_each(mask_all),
        _ => {}
    }
}

async fn api() -> Result<i32> {
    let slot: PageSlot = Arc::new(tokio::sync::Mutex::new(None));
    let done = script::run(
        slot,
        "return browserUse.help()",
        json!({}),
        Duration::from_secs(10),
        Cancellation::new(),
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    match done.result {
        Value::String(text) => println!("{text}"),
        other => println!("{}", serde_json::to_string_pretty(&other)?),
    }
    Ok(0)
}

fn main() {
    use std::io::IsTerminal;
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    // `browser-use <<'EOF'` and `browser-use -e …` mean `run`.
    match argv.first().map(String::as_str) {
        None if !std::io::stdin().is_terminal() => argv.insert(0, "run".into()),
        Some(first)
            if first.starts_with('-') && !matches!(first, "-h" | "--help" | "--version" | "-V") =>
        {
            argv.insert(0, "run".into())
        }
        _ => {}
    }
    let options = match parse(argv.into_iter()) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("browser-use: {e:#}\n\n{USAGE}");
            std::process::exit(2);
        }
    };
    let command = options.command.clone();
    let code = match command.as_str() {
        "" | "-h" | "--help" | "help" => {
            print!("{USAGE}");
            0
        }
        "--version" | "-V" => {
            println!("browser-use {}", env!("CARGO_PKG_VERSION"));
            0
        }
        command @ ("serve" | "run" | "targets" | "api" | "start" | "stop" | "status" | "upload"
        | "uploads" | "profiles" | "extensions" | "doctor" | "snapshot") => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime");
            let result = runtime.block_on(async move {
                match command {
                    "serve" => serve(options).await,
                    "run" => run(options).await,
                    "targets" => targets(options).await,
                    "start" => start(options).await,
                    "stop" => stop(options).await,
                    "status" => status(options).await,
                    "profiles" => profiles(options),
                    "extensions" => extensions(options).await,
                    "doctor" => doctor(options).await,
                    "snapshot" => {
                        let mut options = options;
                        options.code = Some("return await browserUse.snapshot()".into());
                        if options.output.is_none() {
                            options.output = Some("compact".into());
                        }
                        run(options).await
                    }
                    "upload" | "uploads" => upload(options),
                    _ => api().await,
                }
            });
            match result {
                Ok(code) => code,
                Err(e) => {
                    eprintln!("browser-use: {e:#}");
                    if command == "serve" {
                        1
                    } else {
                        2
                    }
                }
            }
        }
        other => {
            eprintln!("browser-use: unknown command {other}\n\n{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Result<Options> {
        parse(list.iter().map(|s| s.to_string()))
    }

    #[test]
    fn arguments_are_strings_and_json_objects_only() {
        let o = args(&[
            "run",
            "--args",
            r#"{"n":1}"#,
            "--arg",
            "q=a=b",
            "-e",
            "return 1",
        ])
        .unwrap();
        assert_eq!(o.command, "run");
        assert_eq!(Value::Object(o.args), json!({"n": 1, "q": "a=b"}));
        assert!(args(&["run", "--args", "[1]"]).is_err());
        assert!(args(&["run", "--arg", "novalue"]).is_err());
        assert!(
            args(&["run", "--no-sandbox"]).is_err(),
            "no Chrome flags from the command line"
        );
        assert!(args(&["run", "-e"]).is_err());
    }

    #[test]
    fn timeouts_stay_in_range() {
        assert_eq!(
            timeout(None).unwrap(),
            Duration::from_millis(DEFAULT_TIMEOUT_MS)
        );
        assert!(timeout(Some(0)).is_err());
        assert!(timeout(Some(MAX_TIMEOUT_MS + 1)).is_err());
    }

    #[test]
    fn remote_endpoints_need_explicit_permission() {
        let o = args(&["run", "--endpoint", "http://198.51.100.7:9222"]).unwrap();
        assert!(endpoint(&o).is_err());
        let o = args(&[
            "run",
            "--endpoint",
            "http://198.51.100.7:9222",
            "--allow-remote",
        ])
        .unwrap();
        assert!(endpoint(&o).unwrap().unwrap().remote);
        // TLS endpoints follow the same rule: local is fine, remote needs the flag.
        let o = args(&["run", "--endpoint", "https://127.0.0.1:9222"]).unwrap();
        assert!(!endpoint(&o).unwrap().unwrap().remote);
        let o = args(&["run", "--endpoint", "wss://198.51.100.7/devtools/browser/x"]).unwrap();
        assert!(endpoint(&o).is_err());
    }
}
