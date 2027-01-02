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

#[test]
fn subcommand_help_never_starts_or_stops_a_session() {
    let home = tempfile::tempdir().unwrap();
    for command in ["start", "run", "serve", "targets", "stop", "status", "snapshot", "profiles", "extensions", "doctor", "upload", "uploads", "api"] {
        for flag in ["--help", "-h"] {
            let out = Command::new(BIN).args([command, flag]).env("BROWSER_USE_HOME", home.path()).output().unwrap();
            assert!(out.status.success(), "{command} {flag}: {out:?}");
            assert!(String::from_utf8_lossy(&out.stdout).starts_with(&format!("Usage: browser-use {command} ")));
        }
    }
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
#[cfg(target_os = "linux")]
fn doctor_distinguishes_basic_store_from_unavailable_keyring() {
    let home = tempfile::tempdir().unwrap();
    let doctor = || {
        let out = Command::new(BIN)
            .args(["doctor", "--session", "work"])
            .env("BROWSER_USE_HOME", home.path())
            .env_remove("DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT")
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/dev/null")
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        let checks = report["checks"].as_array().unwrap();
        let keyring = checks.iter().find(|c| c["check"] == "keyring").unwrap();
        (out.status.code(), keyring.clone())
    };
    assert_eq!(doctor().1["store"], "basic");
    let profile = home.path().join("profiles/work");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(profile.join(".use-system-keyring"), "").unwrap();
    let (exit, check) = doctor();
    assert_eq!(exit, Some(1));
    assert_eq!(check["store"], "system");
    assert_eq!(check["status"], "unknown");
    assert_eq!(check["ok"], false);
}

#[test]
fn shared_profiles_survive_stop_and_cannot_be_uploaded_or_deleted_while_busy() {
    use browser_use_rs::session::{self, Paths};
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(BIN)
            .env_remove("BROWSER_USE_HOME")
            .env_remove("DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT")
            .env("XDG_STATE_HOME", home.path())
            .args(args)
            .output()
            .unwrap()
    };
    let root = home.path().join("browsers/profiles");
    let paths = Paths::new(home.path(), home.path(), "test").with_profiles(root.clone());
    assert!(paths.protected.contains(&root));
    let profile = root.join("work");
    std::fs::create_dir_all(&profile).unwrap();
    let note = profile.join("note.txt");
    std::fs::write(&note, "private").unwrap();
    let held = session::lock_profile(&root, "work").unwrap();
    let list: Value = serde_json::from_slice(&run(&["profiles"]).stdout).unwrap();
    assert_eq!(list["profiles"][0]["profile"], json!(profile));
    assert_eq!(list["profiles"][0]["in_use"], true);
    assert_eq!(list["profiles"][0]["running"], false);
    for action in ["start", "stop"] {
        let flag = if action == "stop" {
            "--delete-profile"
        } else {
            "--headless"
        };
        let output = run(&[action, "--session", "work", flag]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("PROFILE_BUSY"));
    }
    let blocked = run(&["upload", note.to_str().unwrap()]);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("never uploaded"));
    assert!(session::delete_profile(&paths, "work").is_err());
    assert!(session::lock_profile(&root, "../work").is_err());
    drop(held);
    assert!(run(&["stop", "--session", "work"]).status.success());
    assert!(note.is_file());
    assert!(run(&["stop", "--session", "work", "--delete-profile"])
        .status
        .success());
    assert!(!profile.exists());
}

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
        .arg("--json")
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

/// `browser-use start`, heredoc runs on the same tab, the new controls, the
/// human-verification handoff, one run at a time, and `stop`.
#[test]
#[ignore = "needs a real Chrome"]
fn live_cli_managed_session_controls_and_human_check() {
    let site = support::site::start();
    let home = tempfile::tempdir().unwrap();
    let headless = std::env::var_os("DISPLAY").is_none();
    let bu = |args: &[&str], stdin: Option<&str>| -> (i32, Value) {
        let mut child = Command::new(BIN)
            .args(args)
            .arg("--json")
            .env("BROWSER_USE_HOME", home.path())
            .env_remove("DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        if let Some(code) = stdin {
            input.write_all(code.as_bytes()).unwrap();
        }
        drop(input);
        let out = child.wait_with_output().unwrap();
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
    };
    let mut start = vec!["start"];
    if headless {
        start.push("--headless");
    }
    let (code, started) = bu(&start, None);
    assert_eq!(code, 0);
    assert_eq!(started["started"], true);
    let (_, again) = bu(&start, None);
    assert_eq!(again["started"], false, "a running session is reused");
    assert_eq!(again["pid"], started["pid"]);

    // Code on stdin, no endpoint: the managed browser, its first blank page.
    let url = format!("u={}", site.url("/controls"));
    let (code, first) = bu(
        &["--arg", &url],
        Some("await page.goto(browserUse.args.u);\nreturn await page.title();\n"),
    );
    assert_eq!(code, 0);
    assert_eq!(first["result"], "controls");
    let tab = first["targetId"].as_str().unwrap().to_owned();
    for script in ["await browserUse.detach()", "await browserUse.close({})"] {
        let (code, released) = bu(&["-e", script], None);
        assert_eq!(code, 0, "{released}");
        assert_eq!(released["detached"], true);
        assert!(released.get("closed").is_none());
        assert_eq!(released["targetId"], tab.as_str());
        assert_eq!(bu(&["status"], None).1["targetId"], tab.as_str());
    }
    let (_, pages) = bu(&["targets"], None);
    assert_eq!(
        pages.as_array().unwrap().len(),
        1,
        "the start page was reused: {pages}"
    );

    // The next call continues on the same tab with the new controls.
    let (code, controls) = bu(
        &[
            "-e",
            r#"
        const byLabel = await page.selectOption('#size', 'Medium');
        const title = await page.title();
        let disabled; try { await page.selectOption('#size', 'l'); } catch (e) { disabled = e.reason; }
        let missing; try { await page.locator('#size').selectOption('XL'); } catch (e) { missing = e.reason; }
        let typed; try { await page.fill('#size', 'm'); } catch (e) { typed = e.reason; }
        await page.fill('#q', '查询');
        await page.locator('#q').press('Enter');
        return {byLabel, title, disabled, missing, typed, searched: await page.title(),
          first: await page.locator('.item').first().textContent(),
          second: await page.locator('.item').nth(1).textContent(),
          last: await page.locator('.item').last().textContent(),
          none: await page.locator('.item').nth(7).count()};
    "#,
        ],
        None,
    );
    assert_eq!(code, 0, "{controls}");
    assert_eq!(controls["targetId"], tab.as_str());
    assert_eq!(
        controls["result"],
        json!({"byLabel": "m", "title": "size m", "disabled": "disabled", "missing": "no_option", "typed": "not_editable",
               "searched": "searched 查询", "first": "one", "second": "two", "last": "three", "none": 0})
    );
    let (code, bad_key) = bu(&["-e", "await page.press('#q', 'Hyper+A')"], None);
    assert_eq!(code, 1);
    assert!(bad_key["error"]
        .as_str()
        .unwrap()
        .contains("press does not know"));

    // A human check stops the script; nothing is clicked; resume waits for it to clear.
    let url = format!("u={}", site.url("/challenge"));
    let (code, check) = bu(
        &[
            "--arg",
            &url,
            "-e",
            "await page.goto(browserUse.args.u); return 'past'",
        ],
        None,
    );
    assert_eq!(code, 4, "{check}");
    assert_eq!(check["kind"], "human_verification");
    assert!(check["handoff"]
        .as_str()
        .unwrap()
        .contains("never clicks or solves"));
    let (code, resumed) = bu(
        &[
            "-e",
            "return await browserUse.resumeAfterVerification({timeout: 10000})",
        ],
        None,
    );
    assert_eq!(code, 0);
    assert_eq!(resumed["result"]["cleared"], true);
    assert_eq!(resumed["result"]["title"], "welcome");
    let url = format!("u={}", site.url("/widget"));
    assert_eq!(
        bu(
            &["--arg", &url, "-e", "await page.goto(browserUse.args.u)"],
            None
        )
        .0,
        4
    );
    let (code, state) = bu(
        &[
            "-e",
            "return (await browserUse.getBrowserState()).humanVerification.kind",
        ],
        None,
    );
    assert_eq!((code, state["result"].clone()), (0, json!("cloudflare")));
    assert_eq!(
        bu(
            &[
                "-e",
                "return await browserUse.resumeAfterVerification({timeout: 800})"
            ],
            None
        )
        .0,
        4
    );
    assert_eq!(site.count(), 0);

    // One run at a time per session.
    let slow = Command::new(BIN)
        .args([
            "-e",
            "await page.evaluate(() => new Promise(r => setTimeout(r, 2500))); return 'slow'",
        ])
        .env("BROWSER_USE_HOME", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(800));
    let (code, busy) = bu(&["-e", "return 1"], None);
    assert_eq!((code, busy["kind"].clone()), (1, json!("busy")));
    assert!(slow.wait_with_output().unwrap().status.success());

    let (_, status) = bu(&["status"], None);
    assert_eq!(status["running"], true);
    assert_eq!(status["targetId"], tab.as_str());
    let (code, stopped) = bu(&["stop", "--delete-profile"], None);
    assert_eq!((code, stopped["stopped"].clone()), (0, json!(true)));
    std::thread::sleep(Duration::from_millis(500));
    let (_, status) = bu(&["status"], None);
    assert_eq!(status["running"], false);
    let profile = home.path().join("profiles/default");
    assert!(!profile.exists(), "profile removed");
    let left = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            std::fs::read(e.path().join("cmdline"))
                .is_ok_and(|c| String::from_utf8_lossy(&c).contains(&*profile.to_string_lossy()))
        })
        .count();
    assert_eq!(left, 0, "managed Chrome ended");
}

/// The locator, assertion, keyboard and history surface added for parity
/// with dsb scripts, through `serve`.
#[test]
#[ignore = "needs a real Chrome"]
fn live_cli_locators_expect_keyboard_and_history() {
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
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    stdout.next().unwrap().unwrap();
    let mut send = |code: &str| -> Value {
        writeln!(stdin, "{}", json!({"code": code, "args": {"s": site.base}})).unwrap();
        let line = stdout.next().unwrap().unwrap();
        eprintln!("{line}");
        serde_json::from_str(&line).unwrap()
    };
    let reply = send(
        r#"
        const r = {};
        await page.goto(browserUse.args.s + '/parity');
        await page.getByLabel('Email address').fill('a@b.c');
        r.email = await page.getByPlaceholder('you@example').inputValue();
        await page.getByRole('checkbox', {name: 'Newsletter'}).check();
        r.checked = await page.getByLabel('Newsletter').isChecked();
        await page.getByTestId('save-btn').click();
        await expect(page.locator('#status')).toHaveText('Saved!');
        await expect(page.getByRole('button', {name: 'Delete'})).toBeDisabled();
        await expect(page.getByRole('button', {name: 'Save'})).toHaveClass(/primary/);
        await expect(page.getByRole('heading', {name: 'Settings'})).toBeVisible();
        await expect(page).toHaveTitle('parity');
        await expect(page.getByText('Sub item')).toBeHidden();
        await page.locator('#menu').hover();
        await expect(page.getByText('Sub item')).toBeVisible({timeout: 2000});
        await page.locator('#dbl').dblclick();
        r.dbl = await page.locator('#dbl').innerText();
        await page.locator('#keys').type('abc');
        r.keys = await page.locator('#kc').textContent();
        await page.keyboard.press('Enter');
        r.enter = await page.title();
        r.close = await page.getByRole('button', {name: 'Close dialog'}).getAttribute('aria-label');
        r.logo = await page.getByAltText('Company logo').count();
        r.help = await page.getByTitle('Help text').innerText();
        r.cherry = await page.getByText('Cherry', {exact: true}).textContent();
        await expect(page.getByRole('listitem')).toHaveCount(3);
        r.cart = await page.getByRole('region', {name: 'Cart'}).getByRole('button', {name: 'Remove'}).count();
        try { await page.getByRole('button', {name: 'Remove'}).click({timeout: 300}); } catch (e) { r.strict = e.reason; }
        try { await expect(page.locator('#status')).toHaveText('Nope', {timeout: 300}); } catch (e) { r.failed = e.reason; }
        await expect(page.locator('#status')).not.toHaveText('Nope');
        r.evalEl = await page.locator('h1').evaluate((el, suffix) => el.tagName + suffix, '!');
        r.html = (await page.content()).includes('<h1>Settings</h1>');
        await page.getByLabel('Newsletter').uncheck();
        r.unchecked = await page.getByLabel('Newsletter').isChecked();
        await page.getByLabel('Email address').clear();
        await expect(page.getByLabel('Email address')).toBeEmpty();
        r.full = (await page.screenshot({fullPage: true})).height > 0;
        r.element = (await page.locator('h1').screenshot()).height < 100;
        await page.getByRole('link', {name: 'Order form'}).click();
        await page.waitForURL('**/form');
        // Back restores the page from the back/forward cache, title as the script left it.
        await page.goBack();
        r.back = await page.title();
        await page.goForward();
        await page.reload();
        await page.waitForLoadState();
        r.forward = await page.title();
        try { await page.waitForURL(/never/, {timeout: 300}); } catch (e) { r.waitFail = e.reason; }
        return r;
    "#,
    );
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(
        reply["result"],
        json!({"email": "a@b.c", "checked": true, "dbl": "double", "keys": "3", "enter": "typed abc",
               "close": "Close dialog", "logo": 1, "help": "?", "cherry": "Cherry", "cart": 1,
               "strict": "several_matches", "failed": "assertion_failed", "evalEl": "H1!", "html": true,
               "unchecked": false, "full": true, "element": true, "back": "typed abc", "forward": "表单测试",
               "waitFail": "timeout"})
    );
    assert_eq!(site.count(), 0);
    let unsupported = send("await page.keyboard.press('Hyper+A')");
    assert_eq!(unsupported["kind"], "failed");
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

/// Host-granted extras: `start --extension` loads an unpacked extension whose
/// pages a script may then open, and `--upload-dir` lets setInputFiles use
/// files in that folder and nowhere else.
#[test]
#[ignore = "needs a real Chrome"]
fn live_cli_extension_pages_and_uploads() {
    let home = tempfile::tempdir().unwrap();
    let uploads = tempfile::tempdir().unwrap();
    std::fs::write(uploads.path().join("backup.txt"), "hello\n").unwrap();
    std::fs::write(uploads.path().join("second.txt"), "two\n").unwrap();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    std::fs::write(&secret, "not for the page").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&secret, uploads.path().join("link.txt")).unwrap();
    let extension = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/extension");
    let headless = std::env::var_os("DISPLAY").is_none();
    let bu = |args: &[&str], stdin: Option<&str>| -> (i32, Value) {
        let mut child = Command::new(BIN)
            .args(args)
            .arg("--json")
            .env("BROWSER_USE_HOME", home.path())
            .env_remove("DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        if let Some(code) = stdin {
            input.write_all(code.as_bytes()).unwrap();
        }
        drop(input);
        let out = child.wait_with_output().unwrap();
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
    };
    let upload_dir = uploads.path().to_str().unwrap();
    let mut start = vec![
        "start",
        "--extension",
        extension,
        "--upload-dir",
        upload_dir,
    ];
    if headless {
        start.push("--headless");
    }
    let (code, started) = bu(&start, None);
    assert_eq!(code, 0);
    let id = started["extensions"][0].as_str().unwrap().to_owned();
    assert_eq!(id.len(), 32);
    assert_eq!(started["uploadDir"], true);
    let (code, again) = bu(&["start", "--extension", extension], None);
    assert_eq!(
        code, 2,
        "a running session's grants are not changed: {again}"
    );

    // The loaded extension's own page opens; another extension's does not.
    let options = format!("u=chrome-extension://{id}/options.html");
    let (code, opened) = bu(
        &["--arg", &options],
        Some("await page.goto(browserUse.args.u); return await page.title();"),
    );
    assert_eq!(code, 0, "{opened}");
    assert_eq!(opened["result"], "Ext options");
    let (code, refused) = bu(
        &[],
        Some("await page.goto('chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/x.html')"),
    );
    assert_eq!(code, 1);
    assert_eq!(refused["failedStep"]["reason"], "invalid_url");

    // Files from the upload folder reach the page, by name or as a list.
    let (code, listed) = bu(
        &["--arg", &options],
        Some(
            "await page.goto(browserUse.args.u);\n\
             await page.locator('#restore').setInputFiles('backup.txt');\n\
             await expect(page.locator('#out')).toHaveText('backup.txt:hello');\n\
             await page.setInputFiles('#restore', ['backup.txt', 'second.txt']);\n\
             return await page.locator('#out').textContent();",
        ),
    );
    assert_eq!(code, 0, "{listed}");
    assert_eq!(listed["result"], "backup.txt:hello,second.txt:two");

    // Nothing outside the folder: an absolute path, `..`, or a link out of it.
    let escapes = [
        secret.to_str().unwrap().to_owned(),
        format!(
            "../{}/secret.txt",
            outside.path().file_name().unwrap().to_str().unwrap()
        ),
        "link.txt".to_owned(),
    ];
    for name in escapes {
        let arg = format!("f={name}");
        let (code, reply) = bu(
            &["--arg", &arg],
            Some("await page.setInputFiles('#restore', browserUse.args.f)"),
        );
        assert_eq!(code, 1, "{name}: {reply}");
        assert_eq!(
            reply["failedStep"]["reason"], "outside_upload_dir",
            "{name}"
        );
    }
    let (_, after) = bu(&[], Some("return await page.locator('#out').textContent()"));
    assert_eq!(
        after["result"], "backup.txt:hello,second.txt:two",
        "nothing else was set"
    );

    let (code, status) = bu(&["status"], None);
    assert_eq!(code, 0);
    assert_eq!(status["extensions"][0], id.as_str());
    let (code, _) = bu(&["stop", "--delete-profile"], None);
    assert_eq!(code, 0);
}

/// Key combinations, dialogs a script answers, network waits, routes,
/// cookies, iframes, drag and drop, uploads (by path and through the page),
/// the staging area, downloads, PDF and popups, in a managed session.
#[test]
#[ignore = "needs a real Chrome"]
fn live_cli_frames_popups_network_downloads_and_more() {
    let site = support::site::start();
    let home = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let picked = files.path().join("note.txt");
    std::fs::write(&picked, "hello\n").unwrap();
    let secret = files.path().join(".env");
    std::fs::write(&secret, "TOKEN=x\n").unwrap();
    let headless = std::env::var_os("DISPLAY").is_none();
    let bu = |args: &[&str], stdin: Option<&str>| -> (i32, Value) {
        let mut child = Command::new(BIN)
            .args(args)
            .arg("--json")
            .env("BROWSER_USE_HOME", home.path())
            .env_remove("DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        if let Some(code) = stdin {
            input.write_all(code.as_bytes()).unwrap();
        }
        drop(input);
        let out = child.wait_with_output().unwrap();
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
    };
    let mut start = vec!["start", "--allow-routes", "--allow-cookies"];
    if headless {
        start.push("--headless");
    }
    let (code, started) = bu(&start, None);
    assert_eq!(code, 0, "{started}");
    let endpoint = started["endpoint"].as_str().unwrap().to_owned();
    let more = format!("u={}", site.url("/more"));
    let ok = |args: &[&str], code_text: &str| -> Value {
        let (code, reply) = bu(args, Some(code_text));
        assert_eq!(code, 0, "{reply}");
        reply["result"].clone()
    };

    // Key combinations.
    let typed = ok(
        &["--arg", &more],
        "await page.goto(browserUse.args.u);\n\
         await page.locator('#text').press('Control+A');\n\
         await page.keyboard.type('new');\n\
         await page.locator('#second').press('Shift+Tab');\n\
         return [await page.locator('#text').inputValue(), await page.evaluate(() => document.activeElement.id)];",
    );
    assert_eq!(typed, json!(["new", "text"]));

    // Dialogs: accepted with prompt text when asked, dismissed by default.
    let answered = ok(
        &[],
        "await page.handleDialogs({confirm: 'accept', prompt: 'accept', promptText: 'Tong'});\n\
         await page.click('#ask');\n\
         await expect(page.locator('#answer')).toHaveText('true:Tong');\n\
         await page.handleDialogs({confirm: 'dismiss', prompt: 'dismiss'});\n\
         await page.click('#ask');\n\
         await expect(page.locator('#answer')).toHaveText('false:null');\n\
         return (await page.dialogs()).map((d) => d.type + ':' + d.action);",
    );
    assert_eq!(
        answered,
        json!([
            "confirm:accepted",
            "prompt:accepted",
            "confirm:dismissed",
            "prompt:dismissed"
        ])
    );

    // Network waits, started before the click.
    let network = ok(
        &[],
        "const request = page.waitForRequest('**/api/items*');\n\
         const response = page.waitForResponse(/api\\/items/);\n\
         await page.click('#load');\n\
         const r = await response;\n\
         return [(await request).method(), r.status(), r.ok(), (await r.json()).items];",
    );
    assert_eq!(network, json!(["GET", 200, true, ["a", "b"]]));

    // Routes: fulfilled, then aborted, then gone.
    let routed = ok(
        &[],
        "await page.route('**/api/items*', {fulfill: {json: {items: ['x']}}});\n\
         await page.click('#load');\n\
         await expect(page.locator('#items')).toHaveText('200:x');\n\
         await page.route('**/api/items*', {abort: true});\n\
         await page.click('#load');\n\
         await expect(page.locator('#items')).toHaveText('failed');\n\
         await page.unroute();\n\
         await page.click('#load');\n\
         await expect(page.locator('#items')).toHaveText('200:a,b');\n\
         return true;",
    );
    assert_eq!(routed, true);

    // Cookies, only because the session allows them.
    let cookie = format!("base={}", site.base);
    let cookies = ok(
        &["--arg", &cookie],
        "await context.addCookies([{name: 'k', value: 'v', url: browserUse.args.base}]);\n\
         const seen = await page.evaluate(() => document.cookie);\n\
         const listed = (await context.cookies()).some((c) => c.name === 'k');\n\
         await context.clearCookies({name: 'k'});\n\
         return [seen, listed, await page.evaluate(() => document.cookie)];",
    );
    assert_eq!(cookies, json!(["k=v", true, ""]));

    // An iframe of the same site.
    let framed = ok(
        &[],
        "const frame = page.frameLocator('#child');\n\
         await frame.getByLabel('Inner').fill('hi');\n\
         await frame.locator('#go').click();\n\
         await expect(frame.locator('#out')).toHaveText('clicked hi');\n\
         return await frame.locator('#out').textContent();",
    );
    assert_eq!(framed, "clicked hi");

    // HTML5 drag and drop.
    let dragged = ok(
        &[],
        "await page.locator('#drag').dragTo(page.locator('#drop'));\n\
         return await page.locator('#dropped').textContent();",
    );
    assert_eq!(dragged, "payload");

    // Uploads: any file by path, a staged file by name, never a secret.
    let path_arg = format!("f={}", picked.display());
    let uploaded = ok(
        &["--arg", &path_arg],
        "await page.setInputFiles('#file', browserUse.args.f);\n\
         return await page.locator('#picked').textContent();",
    );
    assert_eq!(uploaded, "note.txt:hello");
    let (code, staged) = bu(
        &["upload", picked.to_str().unwrap(), "--name", "staged.txt"],
        None,
    );
    assert_eq!(code, 0, "{staged}");
    assert_eq!(staged["files"][0]["relativePath"], "staged.txt");
    assert_eq!(staged["files"][0]["sha256"].as_str().unwrap().len(), 64);
    let (code, refused) = bu(&["upload", secret.to_str().unwrap()], None);
    assert_eq!(code, 2, "{refused}");
    let secret_arg = format!("f={}", secret.display());
    let (code, refused) = bu(
        &["--arg", &secret_arg],
        Some("await page.setInputFiles('#file', browserUse.args.f)"),
    );
    assert_eq!(code, 1);
    assert_eq!(refused["failedStep"]["reason"], "sensitive_file");
    // Through the page itself, as for a browser on another machine.
    let (code, via_page) = bu(
        &["--endpoint", &endpoint, "--arg", &more],
        Some(
            "await page.goto(browserUse.args.u);\n\
             await page.setInputFiles('#file', ['staged.txt']);\n\
             return await page.locator('#picked').textContent();",
        ),
    );
    assert_eq!(code, 0, "{via_page}");
    assert_eq!(via_page["result"], "staged.txt:hello");
    let (_, listed) = bu(&["uploads"], None);
    assert_eq!(listed["files"].as_array().unwrap().len(), 1);

    // Downloads into the session's folder, under the name the site gave.
    let download = ok(
        &[],
        "const d = page.waitForDownload();\n\
         await page.click('#save');\n\
         return await d;",
    );
    assert_eq!(download["suggestedFilename"], "report.txt");
    let saved = std::path::PathBuf::from(download["path"].as_str().unwrap());
    assert_eq!(saved.file_name().unwrap(), "report.txt");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "attached file\n");

    // PDF: Chrome renders it in both modes since the new headless.
    let (code, pdf) = bu(&[], Some("return await page.pdf()"));
    if code == 0 {
        let path = pdf["result"]["path"].as_str().unwrap();
        assert!(std::fs::read(path).unwrap().starts_with(b"%PDF"));
    } else {
        assert_eq!(pdf["failedStep"]["reason"], "pdf_failed", "{pdf}");
    }

    // A popup: the script follows it.
    let popup = ok(
        &[],
        "await page.click('#open');\n\
         const p = await page.waitForPopup();\n\
         await page.waitForLoadState();\n\
         return [p.attached, await page.title()];",
    );
    assert_eq!(popup, json!([true, "popup page"]));

    let (code, _) = bu(&["stop", "--delete-profile"], None);
    assert_eq!(code, 0);
}

/// `--output compact|json|debug`, `snapshot`, `profiles`, `extensions` and
/// `doctor`; a managed session started again keeps its extensions and their
/// settings unless `--no-extensions`.
#[test]
#[ignore = "needs a real Chrome"]
fn live_cli_output_modes_doctor_and_extension_restart() {
    let home = tempfile::tempdir().unwrap();
    let ext = tempfile::tempdir().unwrap();
    let from = browser_test_site::extension_dir("proxy-settings");
    for entry in std::fs::read_dir(&from).unwrap().flatten() {
        std::fs::copy(entry.path(), ext.path().join(entry.file_name())).unwrap();
    }
    let extension = ext.path().to_str().unwrap();
    let headless = std::env::var_os("DISPLAY").is_none();
    let raw = |args: &[&str], stdin: Option<&str>| -> (i32, String) {
        let mut child = Command::new(BIN)
            .args(args)
            .env("BROWSER_USE_HOME", home.path())
            .env_remove("DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        if let Some(code) = stdin {
            input.write_all(code.as_bytes()).unwrap();
        }
        drop(input);
        let out = child.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        eprintln!("{args:?} -> {} {text}{}", out.status, String::from_utf8_lossy(&out.stderr));
        (out.status.code().unwrap(), text)
    };
    let bu = |args: &[&str], stdin: Option<&str>| -> (i32, Value) {
        let (code, text) = raw(&[args, &["--json"]].concat(), stdin);
        (code, serde_json::from_str(text.trim()).unwrap_or(Value::Null))
    };
    let mut start = vec!["start", "--extension", extension];
    if headless {
        start.push("--headless");
    }
    let (code, started) = bu(&start, None);
    assert_eq!(code, 0, "{started}");
    let id = started["extensions"][0].as_str().unwrap().to_owned();

    // Both spellings of run are compact; programs can request the full envelope.
    let site = support::site::start();
    let (code, json_out) = bu(&["--arg", &format!("u={}", site.url("/form")), "-e", "await page.goto(browserUse.args.u); return await page.title()"], None);
    assert_eq!((code, json_out["ok"].clone(), json_out["result"].clone()), (0, json!(true), json!("表单测试")));
    assert_eq!(raw(&["run", "-e", "return await page.title()"], None), (0, "表单测试\n".into()));
    assert_eq!(raw(&[], Some("return {value: 42}")), (0, "{\"value\":42}\n".into()));
    let (code, compact) = raw(&["--compact", "-e", "return await page.title()"], None);
    assert_eq!((code, compact.as_str()), (0, "表单测试\n"));
    let (code, nothing) = raw(&["--output", "compact", "-e", "await page.title()"], None);
    assert_eq!((code, nothing.as_str()), (0, "OK\n"));
    let (code, failed) = raw(&["-e", "await page.click('#missing', {timeout: 300})"], None);
    assert_eq!(code, 1);
    assert!(failed.starts_with("FAILED: ") || failed.starts_with("NOT_DISPATCHED"), "{failed}");
    let (code, debug) = raw(&["--output", "debug", "-e", "return 1"], None);
    assert_eq!(code, 0);
    assert!(debug.lines().count() > 3 && debug.contains("\"steps\""), "{debug}");
    let (code, snapshot) = raw(&["snapshot"], None);
    assert_eq!(code, 0);
    assert!(snapshot.contains("表单测试") && snapshot.contains("@"), "{snapshot}");

    // Listing and diagnostics, without page contents or full addresses.
    let (code, profiles) = bu(&["profiles"], None);
    assert_eq!(code, 0);
    assert_eq!(profiles["profiles"][0]["session"], "default");
    assert_eq!(profiles["profiles"][0]["running"], true);
    assert_eq!(profiles["profiles"][0]["in_use"], true);
    assert_eq!(
        profiles["profiles"][0]["profile"],
        json!(home.path().join("profiles/default"))
    );
    let (code, listed) = bu(&["extensions"], None);
    assert_eq!(code, 0, "{listed}");
    assert_eq!(listed["extensions"][0]["id"], id.as_str());
    assert_eq!(listed["extensions"][0]["pages"]["popup"], "popup.html");
    let (code, doctor) = bu(&["doctor"], None);
    assert_eq!(code, 0, "{doctor}");
    assert_eq!(doctor["session"]["running"], true);
    assert_eq!(doctor["checks"][0]["check"], "chrome");

    // Change the extension's settings, stop, start again without flags.
    let set = "await browserUse.openExtensionPage({id: browserUse.args.id}); await page.selectOption('#mode', 'fixed'); await page.fill('#host', '127.0.0.1'); await page.fill('#port', '8899'); await page.click('#save'); await page.getByText('saved: fixed').waitFor(); return 1";
    let (code, saved) = bu(&["--arg", &format!("id={id}")], Some(set));
    assert_eq!(code, 0, "{saved}");
    assert_eq!(bu(&["stop"], None).0, 0);
    let mut again = vec!["start"];
    if headless {
        again.push("--headless");
    }
    let (code, restarted) = bu(&again, None);
    assert_eq!(code, 0);
    assert_eq!(restarted["extensions"], json!([id]), "{restarted}");
    let check = "await browserUse.openExtensionPage({id: browserUse.args.id, page: 'popup'}); await page.getByText('proxy 127.0.0.1').waitFor(); return await page.textContent('#current')";
    let (code, kept) = bu(&["--arg", &format!("id={id}")], Some(check));
    assert_eq!(code, 0, "{kept}");
    assert_eq!(kept["result"], "proxy 127.0.0.1:8899");
    assert_eq!(bu(&["stop"], None).0, 0);
    let mut plain = vec!["start", "--no-extensions"];
    if headless {
        plain.push("--headless");
    }
    let (code, bare) = bu(&plain, None);
    assert_eq!(code, 0);
    assert!(bare.get("extensions").is_none(), "{bare}");
    let (_, off) = bu(&[], Some("return await browserUse.extensions()"));
    assert_eq!(off["result"]["available"], false, "{off}");
    assert_eq!(bu(&["stop"], None).0, 0);
}
