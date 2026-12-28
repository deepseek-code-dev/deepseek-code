//! The standalone `browser-use` command against a real Chrome: `serve` keeps
//! one page between requests and refuses an exact replay of an uncertain
//! script; `run` attaches to a running browser and leaves its tab for the
//! next call. Ignored by default; needs Chrome (DEEPSEEK_CODE_BROWSER_CHROME
//! or PATH) as a non-root user. `serve` is headful when DISPLAY is set.

mod support;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_browser-use");

const SUBMIT: &str = "await page.goto(browserUse.args.url); await page.fill('#name', browserUse.args.v); await page.click('#submit'); await page.locator('#receipt').waitFor(); return await page.locator('#receipt').textContent()";

/// Chrome processes whose command line names a `browser-use` profile.
fn leftover_chrome() -> usize {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            std::fs::read(entry.path().join("cmdline"))
                .is_ok_and(|c| String::from_utf8_lossy(&c).contains("browser-use-profile-"))
        })
        .count()
}

#[test]
#[ignore = "needs a real Chrome"]
fn live_cli_serve_keeps_one_page_and_blocks_replay() {
    let site = support::site::start();
    let shots = tempfile::tempdir().unwrap();
    let mut command = Command::new(BIN);
    command.arg("serve").arg("--screenshots").arg(shots.path());
    if std::env::var_os("DISPLAY").is_none() {
        command.arg("--headless");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready: Value = serde_json::from_str(&stdout.next().unwrap().unwrap()).unwrap();
    assert_eq!(ready["event"], "ready");
    let mut send = |request: Value| -> Value {
        writeln!(stdin, "{request}").unwrap();
        let line = stdout.next().unwrap().unwrap();
        eprintln!("{line}");
        serde_json::from_str(&line).unwrap()
    };
    let value = "中文 \"q\" 'x' `y` ${z}\nline";

    // One script does the whole job; the receipt and the server agree.
    let first = send(
        json!({"id": 1, "code": SUBMIT, "args": {"url": site.url("/form"), "v": value}, "state": true}),
    );
    assert_eq!(first["id"], 1);
    assert_eq!(first["ok"], true, "{first}");
    assert!(
        first["result"].as_str().unwrap().contains("中文"),
        "{first}"
    );
    assert_eq!(first["state"]["title"], "表单测试");
    assert_eq!(site.count(), 1);
    let target = first["targetId"].as_str().unwrap().to_owned();

    // The next request sees the same page, without a reload.
    let second = send(
        json!({"id": 2, "code": "console.log('read'); return {receipt: await page.locator('#receipt').textContent(), shot: await page.screenshot()}", "ensure_page": false}),
    );
    assert_eq!(second["ok"], true, "{second}");
    assert_eq!(second["targetId"], target.as_str());
    assert_eq!(second["logs"], json!(["read"]));
    assert_eq!(second["result"]["receipt"], first["result"]);
    let shot = second["result"]["shot"]["path"].as_str().unwrap();
    assert!(
        std::path::Path::new(shot).starts_with(shots.path()),
        "{shot}"
    );
    assert!(std::fs::metadata(shot).unwrap().len() > 1000);
    assert_eq!(site.count(), 1);

    // Known failures and refusals.
    let unsupported = send(json!({"id": 3, "code": "return await page.getByRole('button')"}));
    assert_eq!(unsupported["kind"], "failed", "{unsupported}");
    let bad = send(json!({"id": 4, "code": "return 1", "args": [1]}));
    assert_eq!(bad["kind"], "not_run");
    let garbage = send(json!("not an object"));
    assert_eq!(garbage["kind"], "not_run");

    // An unknown outcome; the exact same script is then refused, not replayed.
    let uncertain = json!({"id": 5, "code": "await page.click('#submit'); await page.evaluate(() => new Promise(() => {}))", "ensure_page": false, "timeout_ms": 1500});
    let unknown = send(uncertain.clone());
    assert_eq!(unknown["kind"], "outcome_unknown", "{unknown}");
    assert_eq!(site.count(), 2, "the click before the hang was sent once");
    let replay = send(uncertain);
    assert_eq!(replay["kind"], "replay_blocked", "{replay}");
    assert_eq!(site.count(), 2, "the replay sent nothing");
    let check = send(
        json!({"id": 6, "code": "return await page.evaluate(() => location.origin)", "ensure_page": false}),
    );
    assert_eq!(check["ok"], true);
    assert_eq!(site.count(), 2);

    // EOF ends the command and the Chrome it launched.
    drop(stdin);
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(std::time::Instant::now() < deadline, "serve did not exit");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(status.success());
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(leftover_chrome(), 0, "no browser-use Chrome left");
}

/// A browser someone else started, with its own page.
struct Running {
    child: std::process::Child,
    port: u16,
    _profile: tempfile::TempDir,
}

impl Running {
    fn start() -> Self {
        let profile = tempfile::tempdir().unwrap();
        let chrome = std::env::var("DEEPSEEK_CODE_BROWSER_CHROME")
            .expect("set DEEPSEEK_CODE_BROWSER_CHROME");
        let child = Command::new(chrome)
            .args([
                "--headless=new",
                "--remote-debugging-port=0",
                "--no-first-run",
                "about:blank",
            ])
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let file = profile.path().join("DevToolsActivePort");
        for _ in 0..200 {
            if let Some(port) = std::fs::read_to_string(&file)
                .ok()
                .and_then(|t| t.lines().next()?.parse().ok())
            {
                return Self {
                    child,
                    port,
                    _profile: profile,
                };
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("Chrome did not start");
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn cli(args: &[&str]) -> (i32, Value) {
    let out = Command::new(BIN)
        .args(args)
        .env_remove("DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    eprintln!(
        "{args:?} -> {} {text}{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    (
        out.status.code().unwrap(),
        serde_json::from_str(text.trim()).unwrap_or(Value::Null),
    )
}

#[test]
#[ignore = "needs a real Chrome"]
fn live_cli_run_attaches_and_leaves_its_tab() {
    let site = support::site::start();
    let mut browser = Running::start();
    let endpoint = format!("http://127.0.0.1:{}", browser.port);
    let url = format!("url={}", site.url("/form"));
    let pages = |endpoint: &str| {
        cli(&["targets", "--endpoint", endpoint])
            .1
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(pages(&endpoint), 1);

    // First call: a new tab, left open, named in the reply.
    let (code, first) = cli(&[
        "run",
        "--endpoint",
        &endpoint,
        "-e",
        "await page.goto(browserUse.args.url); return await page.title()",
        "--arg",
        &url,
    ]);
    assert_eq!(code, 0);
    assert_eq!(first["result"], "表单测试");
    let target = first["targetId"].as_str().unwrap().to_owned();
    assert_eq!(pages(&endpoint), 2, "the tab stays for the next call");

    // Second call: the same tab, by its id.
    let (code, second) = cli(&["run", "--endpoint", &endpoint, "--target", &target, "--args", r#"{"v":"第二次"}"#, "-e", "await page.fill('#name', browserUse.args.v); await page.click('#submit'); await page.locator('#receipt').waitFor(); return await page.locator('#receipt').textContent()"]);
    assert_eq!(code, 0);
    assert!(second["result"].as_str().unwrap().contains("第二次"));
    assert_eq!(site.count(), 1);

    // An unknown outcome exits with 3; the page is still there.
    let (code, unknown) = cli(&[
        "run",
        "--endpoint",
        &endpoint,
        "--target",
        &target,
        "--timeout-ms",
        "1500",
        "-e",
        "await page.evaluate(() => new Promise(() => {}))",
    ]);
    assert_eq!(code, 3, "{unknown}");
    assert_eq!(unknown["kind"], "outcome_unknown");
    let (code, url_now) = cli(&[
        "run",
        "--endpoint",
        &endpoint,
        "--target",
        &target,
        "-e",
        "return await page.url()",
    ]);
    assert_eq!(code, 0);
    assert!(url_now["result"].as_str().unwrap().ends_with("/form"));

    // --close-tab closes only a tab this call opened.
    assert_eq!(
        cli(&[
            "run",
            "--endpoint",
            &endpoint,
            "--target",
            &target,
            "--close-tab",
            "-e",
            "return 1"
        ])
        .0,
        2
    );
    let (code, once) = cli(&[
        "run",
        "--endpoint",
        &endpoint,
        "--close-tab",
        "-e",
        "return 1",
    ]);
    assert_eq!(code, 0);
    assert!(once.get("targetId").is_none());
    assert_eq!(pages(&endpoint), 2);

    // A failed script exits with 1; an unknown target is refused.
    assert_eq!(
        cli(&[
            "run",
            "--endpoint",
            &endpoint,
            "--target",
            &target,
            "-e",
            "return await page.click('#nothing', {timeout: 300})"
        ])
        .0,
        1
    );
    assert_eq!(
        cli(&[
            "run",
            "--endpoint",
            &endpoint,
            "--target",
            "0000",
            "-e",
            "return 1"
        ])
        .0,
        1
    );

    // Without --allow-remote a non-loopback endpoint is refused before connecting.
    let lan = {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        socket.connect("203.0.113.1:9").unwrap();
        socket.local_addr().unwrap().ip().to_string()
    };
    assert_eq!(
        cli(&[
            "run",
            "--endpoint",
            &format!("http://{lan}:{}", browser.port),
            "-e",
            "return 1"
        ])
        .0,
        2
    );
    assert!(
        browser.child.try_wait().unwrap().is_none(),
        "the browser keeps running"
    );
}
