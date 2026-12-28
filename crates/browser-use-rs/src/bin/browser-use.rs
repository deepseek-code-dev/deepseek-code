//! `browser-use`: the native Browser as a standalone command for other agents.
//!
//! `serve` keeps one page between scripts (JSON lines on stdin and stdout);
//! `run` executes one script against a browser that is already running and
//! leaves its tab for the next call. Chrome, its arguments and any CDP
//! endpoint come from this command line or the environment, never from a
//! script. Nothing here starts Node.js, Java, Python or dsb.

use anyhow::{bail, ensure, Context, Result};
use browser_use_rs::{
    connect::{ALLOW_REMOTE_ENV, ENDPOINT_ENV},
    script::{self, PageSlot, ScriptFailure},
    Cancellation, ControlledPage, Endpoint, LaunchOptions, PageSource, TargetChoice,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const USAGE: &str = r#"browser-use: run Browser JavaScript against Chrome over CDP (no Node.js, Java or dsb)

USAGE
  browser-use serve [--headless] [--chrome PATH] [--endpoint URL [--allow-remote] [--target ID]]
                    [--screenshots DIR]
  browser-use run (-e CODE | --file PATH | --file -) [--arg KEY=VALUE]... [--args JSON]
                  [--endpoint URL] [--allow-remote] [--target ID | --close-tab]
                  [--timeout-ms N] [--state] [--screenshots DIR]
  browser-use targets [--endpoint URL] [--allow-remote]
  browser-use api
  browser-use --version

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
run     One script against an already running browser (--endpoint or
        DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT). Opens a new tab unless --target is
        given and leaves it open; the reply carries its targetId for the next
        call. --close-tab closes a tab this call opened. Exit status: 0 ok,
        1 failed or not run, 3 outcome unknown, 2 usage.
targets Lists the endpoint's pages and webviews (id, type, title, redacted URL)
        without attaching to any of them.
api     Prints the supported script API.

A non-loopback endpoint also needs --allow-remote (or
DEEPSEEK_CODE_BROWSER_CDP_ALLOW_REMOTE=1): CDP has no authentication.
Only http:// and ws:// endpoints; use an SSH tunnel for a remote machine.
If an outcome is unknown, never run the same script again: check the page
(for example `return await page.evaluate(() => location.origin)`) and the
business receipt first. serve refuses an exact replay of an uncertain script.
"#;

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
                Ok(page) => {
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
                let mut body =
                    json!({"ok": false, "kind": "failed", "error": message, "steps": steps});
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
        if let Some(page) = self.slot.lock().await.as_ref() {
            if let Some(target) = page.target_id() {
                body["targetId"] = json!(target);
            }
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

async fn run(o: Options) -> Result<i32> {
    ensure!(endpoint(&o)?.is_some(), "run needs a running browser: pass --endpoint or set {ENDPOINT_ENV} (use serve to launch Chrome)");
    let code = match (&o.code, o.file.as_deref()) {
        (Some(code), None) => code.clone(),
        (None, Some("-")) => {
            let mut code = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut code)?;
            code
        }
        (None, Some(path)) => {
            std::fs::read_to_string(path).with_context(|| format!("cannot read {path}"))?
        }
        _ => bail!("pass exactly one of -e CODE or --file PATH"),
    };
    ensure!(
        !(o.close_tab && o.target.is_some()),
        "--close-tab only closes a tab this call opened"
    );
    let mut host = host(&o)?;
    let request = json!({"code": code, "args": Value::Object(o.args.clone()), "timeout_ms": timeout(o.timeout_ms)?.as_millis() as u64, "state": o.state});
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
    println!("{reply}");
    Ok(match reply["kind"].as_str() {
        None => 0,
        Some("outcome_unknown") => 3,
        Some(_) => 1,
    })
}

async fn targets(o: Options) -> Result<i32> {
    let endpoint =
        endpoint(&o)?.with_context(|| format!("targets needs --endpoint or {ENDPOINT_ENV}"))?;
    println!("{}", endpoint.pages(CONNECT_TIMEOUT).await?);
    Ok(0)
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
    let options = match parse(std::env::args().skip(1)) {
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
        command @ ("serve" | "run" | "targets" | "api") => {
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
        let o = args(&["run", "--endpoint", "https://127.0.0.1:9222"]).unwrap();
        assert!(endpoint(&o).is_err(), "no https yet");
    }
}
