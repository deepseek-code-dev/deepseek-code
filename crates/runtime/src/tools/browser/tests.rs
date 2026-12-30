use super::*;
use std::sync::{Arc, Mutex};

pub(crate) type Calls = Arc<Mutex<Vec<Value>>>;

/// A Browser for tests of the tool loop: it answers by the code it is sent,
/// with the same failure kinds and recovery targets as the real one, and
/// records every call. It opens no page and starts no Chrome.
#[derive(Clone)]
pub(crate) struct Fake {
    pub(crate) calls: Calls,
}

pub(crate) async fn mock() -> (Fake, Calls) {
    let calls = Calls::default();
    (Fake { calls: calls.clone() }, calls)
}

const FAKE_BASE: &str = "fake";

impl Fake {
    /// The binding line: the task of the last call, as the real Browser binds it.
    pub(crate) fn hint(&self) -> String {
        let calls = self.calls.lock().unwrap();
        match calls.iter().rev().find(|call| call["code"] != ORIGIN_CHECK) {
            Some(call) => bound(call["id"].as_i64().unwrap_or(72)),
            None => UNBOUND.into(),
        }
    }

    pub(crate) async fn execute(&self, root: &Path, session: &str, input: &Value) -> Result<Value> {
        let code = input["code"].as_str().context("Expected JavaScript in code")?.to_owned();
        let id = input.get("task_id").map(task_number).transpose()?.unwrap_or(72);
        self.calls.lock().unwrap().push(json!({"id":id,"code":code,"args":input["args"]}));
        let reply = match code.as_str() {
            "busy" => return Err(failure(Some(BrowserFailure::Busy), format!("{}\nAnother Browser call of this session is running; no script sent", bound(id)))),
            "throw Error('oops')" | "null response" => {
                return Err(BrowserError {
                    kind: Some(BrowserFailure::OutcomeUnknown),
                    message: format!("{}\nA page action was sent and its result is unknown: oops. failedStep: script", bound(id)),
                    target: Some(BrowserTarget { base: FAKE_BASE.into(), session: session.into(), id }),
                }
                .into())
            }
            "return await page.url()" => json!({"ok":true,"data":{"result":"about:blank"}}),
            _ => json!({"ok":true,"data":{"result":"Fixture"}}),
        };
        output::render(root, id, &reply).map(Value::String)
    }
}

impl CheckOrigin for Fake {
    fn check_origin<'a>(
        &'a self,
        _root: &'a Path,
        session: &'a str,
        target: &'a BrowserTarget,
        explicit: bool,
    ) -> impl std::future::Future<Output = OriginCheck> + Send + 'a {
        async move {
            if target.base != FAKE_BASE || target.session != session {
                return OriginCheck::Failed(OriginFailure::Binding);
            }
            let mut calls = self.calls.lock().unwrap();
            let first = !calls.iter().any(|call| call["code"] == ORIGIN_CHECK);
            calls.push(json!({"id":target.id,"code":ORIGIN_CHECK,"args":{}}));
            match target.id {
                76 => OriginCheck::Closed,
                73 if first => OriginCheck::Failed(OriginFailure::Unavailable),
                74 if calls.len() <= 6 => OriginCheck::Failed(OriginFailure::Timeout(if explicit { 25 } else { 7 })),
                _ => OriginCheck::Checked,
            }
        }
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn encrypted_fixture(args: &Value) -> Value {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use ring::{aead, agreement, rand::SystemRandom};
    use sha2::{Digest, Sha256};

    let public = STANDARD
        .decode(args["publicKey"].as_str().unwrap())
        .unwrap();
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, public);
    let private =
        agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new())
            .unwrap();
    let public = private.compute_public_key().unwrap();
    let key = agreement::agree_ephemeral(private, &peer, |shared| {
        aead::UnboundKey::new(&aead::AES_256_GCM, &Sha256::digest(shared)).unwrap()
    })
    .unwrap();
    let mut data = b"issued-fixture".to_vec();
    aead::LessSafeKey::new(key)
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key([0; 12]),
            aead::Aad::empty(),
            &mut data,
        )
        .unwrap();
    if args["selector"] == "#tampered" {
        data[0] ^= 1;
    }
    json!({"key":STANDARD.encode(public),"nonce":STANDARD.encode([0;12]),"data":STANDARD.encode(data)})
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[test]
fn a_vault_save_takes_only_authenticated_ciphertext_for_a_new_field() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let vault = deepseek_code_vault::Vault::open(tmp.path())?;
    vault.initialize(Some("fixture passphrase"))?;
    let access = deepseek_code_vault::References::new(vault.clone());
    let args = |selector: &str| json!({"name":"demo","field":"token","origin":"https://example.org","selector":selector});
    for bad in [
        json!({"name":"demo","field":"token","origin":"https://example.org/","selector":"#new"}),
        json!({"name":"demo","field":"token","origin":"http://example.org","selector":"#new"}),
        json!({"name":"demo","field":"token","origin":"https://example.org","selector":"#new","extra":1}),
        json!({"name":"de mo","field":"token","origin":"https://example.org","selector":"#new"}),
    ] {
        assert!(save::SavePlan::new(bad, &access).is_err());
    }
    // The page's reply is checked: a refusal names a fixed reason, tampering saves nothing.
    let plan = save::SavePlan::new(args("#masked"), &access)?;
    let error = plan.finish(&json!({"refused":"masked"}), &access).unwrap_err();
    assert!(format!("{error:#}").contains("value is masked"));
    let plan = save::SavePlan::new(args("#tampered"), &access)?;
    let sealed = encrypted_fixture(&plan.args);
    assert!(plan.finish(&sealed, &access).is_err());
    assert!(vault.list()?.is_empty());
    let plan = save::SavePlan::new(args("#new"), &access)?;
    let sealed = encrypted_fixture(&plan.args);
    assert_eq!(plan.finish(&sealed, &access)?, "Saved vault://demo/token");
    assert_eq!(&*access.expand("vault://demo/token")?, "issued-fixture");
    // The same field is never overwritten.
    assert!(save::SavePlan::new(args("#new"), &access).is_err());
    Ok(())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn native_site() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                    break;
                }
                if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let page = if line.starts_with("POST") {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                format!("已收到：{}", String::from_utf8_lossy(&body))
            } else {
                "<!doctype html><meta charset=utf-8><title>native</title><textarea id=name></textarea>\
                 <button id=go onclick=\"fetch('/s',{method:'POST',body:document.getElementById('name').value}).then(r=>r.text()).then(t=>{const p=document.createElement('p');p.id='receipt';p.textContent=t;document.body.append(p)})\">go</button>".into()
            };
            let mut stream = stream;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
        }
    });
    (base, count)
}

/// The native backend with Vault references: the value reaches the page, but
/// the result, logs, errors and dialogs that could echo it never come back.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_native_vault_args_are_withheld() -> Result<()> {
    verify_vault_page(false).await
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "set BROWSER_USE_TEST_BIN to the built browser-use and BROWSER_TEST_DISPLAY to a local display"]
async fn live_native_managed_session() -> Result<()> {
    verify_vault_page(true).await
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn verify_vault_page(managed: bool) -> Result<()> {
    use deepseek_code_vault::{Entry, Fields, Vault, Zeroizing};
    use std::sync::atomic::Ordering;
    let (base, submissions) = native_site();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let vault = Vault::open(&root)?;
    vault.initialize(Some("fixture passphrase"))?;
    let secret = "fixture-native-secret";
    vault.save(
        &Entry {
            name: "login".into(),
            fields: vec!["token".into()],
            enabled: true,
            ..Entry::default()
        },
        &Fields::from([("token".into(), Zeroizing::new(secret.to_owned()))]),
    )?;
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-vault", &input, false, None).await }
    };
    // Without the turn's Vault access nothing is read and nothing is sent.
    let refused = run(json!({"code":"return 1","args":{"t":"vault://login/token"}}))
        .await
        .unwrap_err();
    ensure!(format!("{refused:#}").contains("Vault access"), "{refused:#}");
    let home = crate::data_layout::DataLayout::from_root(&root).state_dir("browser-native");
    let cli = |args: &[&str]| -> Result<std::process::Output> {
        Ok(std::process::Command::new(std::env::var("BROWSER_USE_TEST_BIN")?)
            .env("BROWSER_USE_HOME", &home)
            .env_remove("DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT")
            .args(args).args(["--session", "fixture"]).output()?)
    };
    // Stop only this temporary fixture, including on an early test failure.
    struct Cleanup<'a>(&'a dyn Fn(&[&str]) -> Result<std::process::Output>);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = (self.0)(&["stop"]);
        }
    }
    let _cleanup = managed.then(|| Cleanup(&cli));
    if managed {
        let display = std::env::var("BROWSER_TEST_DISPLAY")?;
        let visible = run(json!({"display":display,"code":"return await page.title()"})).await?;
        ensure!(visible.is_string());
        let mismatch = run(json!({"session":"fixture","code":"return 1"})).await.unwrap_err();
        ensure!(mismatch.to_string().contains("SESSION_MISMATCH"));
        let closed = run(json!({"code":"await browserUse.close({})", "ensure_page":false})).await?;
        ensure!(closed.as_str().is_some_and(|s| s.contains("Closed the native page.") && !s.contains("Detached")), "{closed}");
        let start = cli(&["start", "--headless"])?;
        ensure!(start.status.success(), "{start:?}");
        let state_file = home.join("fixture.json");
        let original = std::fs::read(&state_file)?;
        let mut wrong: Value = serde_json::from_slice(&original)?;
        wrong["endpoint"] = json!("http://127.0.0.1:1");
        std::fs::write(&state_file, serde_json::to_vec(&wrong)?)?;
        let refused = run(json!({"session":"fixture","code":"return 1"})).await;
        std::fs::write(&state_file, original)?;
        let error = refused.unwrap_err();
        ensure!(format!("{error:#}").contains("endpoint mismatch"), "{error:#}");
        let status = run(json!({"session":"fixture","code":"return await browserUse.status()"})).await?;
        ensure!(status.as_str().is_some_and(|s| s.contains("browser-use session") && s.contains("fixture")), "{status}");
        let detached = run(json!({"code":"await browserUse.detach()", "ensure_page":false})).await?;
        ensure!(detached.as_str().is_some_and(|s| s.contains("tab was left open") && !s.contains("Closed")), "{detached}");
        let before = cli(&["run", "-e", "await page.evaluate(() => document.title='fixture-tab')"])?;
        ensure!(before.status.success(), "{before:?}");
        let selected = run(json!({"session":"fixture","code":"return await page.title()"})).await?;
        ensure!(selected == "fixture-tab", "{selected}");
        ensure!(native::binding_hint(&root, "live-vault").contains("Browser: connected; page: open"));
        let busy = cli(&["run", "-e", "return 1"])?;
        ensure!(!busy.status.success() && busy.stdout.starts_with(b"BUSY:"));
    }
    let (typed, thrown, echoed) = crate::tools::vault::scope(Some(vault), async {
        let typed = run(json!({"code":"await page.goto(browserUse.args.url); await page.fill('#name', browserUse.args.t); await page.click('#go'); await page.locator('#receipt').waitFor(); console.log(browserUse.args.t); return await page.locator('#receipt').textContent()",
            "args":{"url":format!("{base}/form"),"t":"vault://login/token"},"state":true})).await;
        let thrown = run(json!({"code":"await page.evaluate((t) => alert(t), browserUse.args.t); throw new Error(browserUse.args.t)",
            "args":{"t":"vault://login/token"},"ensure_page":false})).await;
        let echoed = run(json!({"code":"await page.click('#missing', {timeout: 300})",
            "args":{"t":"vault://login/token"},"ensure_page":false})).await;
        (typed, thrown, echoed)
    })
    .await;
    let typed = typed?;
    let typed = typed.as_str().unwrap();
    println!("{typed}");
    ensure!(typed.contains("The result is withheld") && !typed.contains(secret), "{typed}");
    ensure!(submissions.load(Ordering::SeqCst) == 1, "the value was submitted once");
    let thrown = format!("{:#}", thrown.unwrap_err());
    println!("{thrown}");
    ensure!(thrown.contains("withheld") && !thrown.contains(secret), "{thrown}");
    let echoed = format!("{:#}", echoed.unwrap_err());
    ensure!(echoed.contains("Step click failed (not_found)") && !echoed.contains(secret), "{echoed}");
    // A later call without Vault args sees the page as it is.
    let receipt = run(json!({"code":"return await page.locator('#receipt').textContent()","ensure_page":false})).await?;
    ensure!(receipt.as_str().unwrap().contains(secret), "the page itself shows what it got");
    if managed {
        let detached = run(json!({"code":"await browserUse.detach()", "ensure_page":false, "output":"normal"})).await?;
        ensure!(detached.as_str().is_some_and(|s| s.contains("detached:") && !s.contains("closed:")), "{detached}");
        ensure!(native::binding_hint(&root, "live-vault").contains("page: none"));
        let after = cli(&["run", "-e", "return await page.title()"])?;
        ensure!(after.status.success() && after.stdout == b"native\n", "{after:?}");
        use crate::tools::BrowserCommand;
        let connected = BrowserCommand::Connect("fixture".into()).run(&root, "live-vault").await?;
        ensure!(connected.contains("CLI session: fixture"), "{connected}");
        ensure!(BrowserCommand::Status.run(&root, "live-vault").await? == connected);
        let detached = BrowserCommand::Disconnect.run(&root, "live-vault").await?;
        ensure!(detached.contains("page: none"), "{detached}");
        ensure!(cli(&["stop"])?.status.success());
        let missing = run(json!({"session":"fixture","code":"return 1"})).await.unwrap_err();
        ensure!(format!("{missing:#}").contains("SESSION_NOT_RUNNING"));
        let ext = browser_fixtures::extension_dir("notes");
        let start = cli(&["start", "--headless", "--extension", ext.to_str().unwrap()])?;
        ensure!(start.status.success(), "{start:?}");
        run(json!({"session":"fixture","code":"return await browserUse.status()"})).await?;
        let vault = Vault::open(&root)?;
        let denied = crate::tools::vault::scope(Some(vault), run(json!({
            "code":"return 1", "args":{"t":"vault://login/token"}, "ensure_page":false
        }))).await;
        run(json!({"code":"await browserUse.detach()", "ensure_page":false})).await?;
        let denied = denied.unwrap_err();
        ensure!(format!("{denied:#}").contains("VAULT_EXTENSIONS"), "{denied:#}");
        return Ok(());
    }
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires sandboxed Chrome and DEEPSEEK_CODE_BROWSER_NATIVE_HEADLESS=1"]
async fn live_navigation_timeout_origin() -> Result<()> {
    use std::time::{Duration, Instant};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/blocked", listener.local_addr()?);
    let tmp = tempfile::tempdir()?;
    // A visible title doesn't imply that the renderer can answer evaluate.
    // Hold a synchronous resource beyond the navigation and two old 7s looks.
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        listener.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut first = String::new();
                let _ = BufReader::new(&mut stream).read_line(&mut first).await;
                if first.contains("/slow") {
                    tokio::time::sleep(Duration::from_secs(50)).await;
                }
                let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<title>Access blocked</title><script>const xhr=new XMLHttpRequest(); xhr.open('GET','/slow',false); xhr.send()</script>").await;
            });
        }
    });
    let root = tmp.path();
    let run = |input: Value| async move {
        native::execute(root, "navigation", &input, false, None).await
    };
    let start = Instant::now();
    let error = run(json!({"code":"await page.goto(browserUse.args.url,{timeout:45000})", "args":{"url":url}, "timeout_ms":60000})).await.unwrap_err();
    eprintln!("navigation {:?}: {error:#}", start.elapsed());
    assert!(error
        .to_string()
        .contains("navigation was sent but not confirmed"));
    let target = unknown_target(&error).context("missing native target")?;
    let check = native::check_origin(tmp.path(), "navigation", target, false).await;
    eprintln!("automatic {:?}: {check:?}", start.elapsed());
    assert_eq!(check, OriginCheck::Failed(OriginFailure::Timeout(7)));
    let again = native::check_origin(tmp.path(), "navigation", target, true).await;
    eprintln!("explicit {:?}: {again:?}", start.elapsed());
    let title = run(json!({"code":"return await page.title()", "ensure_page":false})).await?;
    run(json!({"code":"await browserUse.close({})", "ensure_page":false})).await?;
    server.abort();
    assert!(title.as_str().unwrap().contains("Access blocked"));
    assert_eq!(again, OriginCheck::Checked);
    Ok(())
}

/// The native backend against a real Chrome: start, reuse across calls,
/// Busy, recovery check, crash, reopen and close. Needs a non-root user, a
/// display (Xvfb counts) and Chrome (DEEPSEEK_CODE_BROWSER_CHROME or PATH).
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_native_owned_page() -> Result<()> {
    use std::sync::atomic::Ordering;
    let (base, submissions) = native_site();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-native", &input, false, None).await }
    };
    let first = run(json!({"code":"await page.goto(browserUse.args.url); await page.fill('#name', browserUse.args.v); await page.click('#go'); await page.locator('#receipt').waitFor(); return await page.locator('#receipt').textContent()",
        "args":{"url":format!("{base}/form"),"v":"中文 \"q\"\nline"},"state":true})).await?;
    println!("{first}");
    let first = first.as_str().unwrap();
    ensure!(first.contains("Task binding: bound") && first.contains("已收到：中文"), "first call");
    ensure!(first.contains("Page: \"native\"") && first.contains("/form"), "state:true shows URL and title");
    ensure!(submissions.load(Ordering::SeqCst) == 1, "one submission");
    // Reuse: the same page, read-only, no reload and no second submission.
    let second = run(json!({"code":"return await page.locator('#receipt').textContent()","ensure_page":false})).await?;
    ensure!(second.as_str().unwrap().contains("已收到：中文"), "page reused: {second}");
    ensure!(submissions.load(Ordering::SeqCst) == 1, "still one submission");
    // A screenshot the call took is attached only when asked, as image bytes.
    let shot = run(json!({"code":"const s = await page.screenshot(); return s.width > 0","ensure_page":false,"attach_images":true})).await?;
    let images = shot["__browser_images"].as_array().context("attached image")?;
    ensure!(images.len() == 1 && images[0]["mimeType"] == "image/png", "one PNG attached");
    ensure!(shot["content"].as_str().is_some_and(|text| text.trim() == "true" && !text.contains("iVBOR")), "{shot}");
    let plain = run(json!({"code":"await page.screenshot(); return 1","ensure_page":false})).await?;
    ensure!(plain.is_string(), "no attachment unless asked");
    // A concurrent call of the same session is Busy and sends nothing.
    let slow = run(json!({"code":"await page.locator('#never').waitFor({timeout: 1500}).catch(() => {}); return 1","ensure_page":false}));
    let racing = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        run(json!({"code":"await page.click('#go'); return 2","ensure_page":false})).await
    };
    let (slow, racing) = tokio::join!(slow, racing);
    slow?;
    let busy = racing.unwrap_err();
    ensure!(classify_failure(&busy) == Some(BrowserFailure::Busy), "{busy:#}");
    ensure!(submissions.load(Ordering::SeqCst) == 1, "busy call sent nothing");
    // An unknown outcome carries a native target, and the fixed check reads the live page.
    let unknown = run(json!({"code":"await page.evaluate(() => new Promise(() => {}))","ensure_page":false,"timeout_ms":1500})).await.unwrap_err();
    ensure!(classify_failure(&unknown) == Some(BrowserFailure::OutcomeUnknown), "{unknown:#}");
    let target = unknown_target(&unknown).cloned().context("native target")?;
    ensure!(native::check_origin(tmp.path(), "live-native", &target, false).await == OriginCheck::Checked, "origin check");
    // A crashed Chrome: the binding stays, the page is gone, ensure_page:false opens nothing.
    let pid = {
        let paths = browser_use_rs::session::Paths::new(
            &crate::data_layout::DataLayout::from_root(tmp.path()).state_dir("browser-native"),
            &crate::data_layout::DataLayout::from_root(tmp.path()).cache_dir("tool-outputs").join("browser-native"),
            "live-native",
        );
        let controller = browser_use_rs::session::current(&paths).context("controller")?;
        let slot = controller.slot.lock().await;
        slot.as_ref().and_then(browser_use_rs::ControlledPage::pid).context("pid")?
    };
    // SAFETY: the test's own Chrome.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    ensure!(native::check_origin(tmp.path(), "live-native", &target, false).await == OriginCheck::Closed, "closed after crash");
    let none = run(json!({"code":"return await page.url()","ensure_page":false})).await.unwrap_err();
    ensure!(format!("{none:#}").contains("no_page"), "{none:#}");
    ensure!(native::binding_hint(tmp.path(), "live-native").contains("bound (task_id="), "binding kept");
    // ensure_page opens a fresh page and says so; nothing is replayed.
    let reopened = run(json!({"code":"return await page.url()"})).await?;
    println!("{reopened}");
    ensure!(reopened.as_str().unwrap().contains("about:blank"), "fresh page");
    ensure!(submissions.load(Ordering::SeqCst) == 1, "no replay after reopen");
    let closed = run(json!({"code":"await browserUse.close({}); return 'closed'","ensure_page":false})).await?;
    ensure!(closed.as_str().unwrap().starts_with("closed"), "closed");
    Ok(())
}

#[cfg(target_os = "linux")]
fn pss_kib(pid: u32) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
    };
    Some((field("Pss:")?, field("Swap:").unwrap_or(0)))
}

/// Summed PSS and swap (KiB) and process count of a process group.
#[cfg(target_os = "linux")]
fn group_pss_kib(pgid: u32) -> (u64, u64, usize) {
    let mut total = (0, 0, 0);
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else { continue };
        if rest.split_whitespace().nth(2).and_then(|g| g.parse::<u32>().ok()) != Some(pgid) {
            continue;
        }
        if let Some((pss, swap)) = pss_kib(pid) {
            total = (total.0 + pss, total.1 + swap, total.2 + 1);
        }
    }
    total
}

/// Native latency and memory samples for the acceptance record (phase D).
/// Writes raw samples and a summary to BROWSER_NATIVE_BENCH_OUT. Same entry
/// as an approved Browser call (`native::execute`), local page, real Chrome.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark: needs a real Chrome and a display"]
async fn bench_native_latency_and_memory() -> Result<()> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Instant;
    let out = std::env::var("BROWSER_NATIVE_BENCH_OUT").context("BROWSER_NATIVE_BENCH_OUT")?;
    let cold_runs: usize = std::env::var("BENCH_COLD").ok().and_then(|v| v.parse().ok()).unwrap_or(7);
    let warm_rounds: usize = std::env::var("BENCH_WARM").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    let (base, submissions) = native_site();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let me = std::process::id();
    let run = |session: String, input: Value| {
        let root = root.clone();
        async move { native::execute(&root, &session, &input, false, None).await }
    };
    let chrome_pid = |session: &str| {
        let layout = crate::data_layout::DataLayout::from_root(&root);
        let paths = browser_use_rs::session::Paths::new(
            &layout.state_dir("browser-native"),
            &layout.cache_dir("tool-outputs").join("browser-native"),
            session,
        );
        browser_use_rs::session::current(&paths)
    };
    let form_url = format!("{base}/form");
    // Warm the process itself (allocator, TLS, runtime) without any Browser use.
    let _ = run("bench-help".into(), json!({"code":"return browserUse.help()","ensure_page":false})).await?;
    let before = pss_kib(me).context("self pss")?;

    // Cold: a new session each time; from dispatch to the first title.
    let mut cold = Vec::new();
    for i in 0..cold_runs {
        let session = format!("bench-cold-{i}");
        let start = Instant::now();
        let result = run(session.clone(), json!({"code":"await page.goto(browserUse.args.url); return await page.title()","args":{"url":form_url}})).await;
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let ok = result.as_ref().is_ok_and(|v| v.to_string().contains("native"));
        cold.push(json!({"ms": ms, "ok": ok}));
        run(session, json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    }

    // Warm: one session, warmed up, then the four operations alternated.
    let warm = "bench-warm".to_string();
    run(warm.clone(), json!({"code":"await page.goto(browserUse.args.url); return await page.title()","args":{"url":form_url}})).await?;
    let pid = {
        let controller = chrome_pid(&warm).context("controller")?;
        let slot = controller.slot.lock().await;
        slot.as_ref().and_then(browser_use_rs::ControlledPage::pid).context("pid")?
    };
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let idle_self = pss_kib(me).context("self pss")?;
    let idle_chrome = group_pss_kib(pid);
    let ops: [(&str, Value, &str); 4] = [
        ("empty", json!({"code":"return 1","ensure_page":false}), "1"),
        ("title", json!({"code":"return await page.title()","ensure_page":false}), "native"),
        ("form", json!({"code":"await page.goto(browserUse.args.url); await page.fill('#name', browserUse.args.v); await page.click('#go'); await page.locator('#receipt').waitFor(); return await page.locator('#receipt').textContent()","args":{"url":form_url,"v":"bench"},"ensure_page":false}), "已收到：bench"),
        ("screenshot", json!({"code":"return await page.screenshot()","ensure_page":false}), ".png"),
    ];
    for _ in 0..3 {
        for (_, input, _) in &ops {
            run(warm.clone(), input.clone()).await?;
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let peak_self = Arc::new(AtomicU64::new(0));
    let peak_chrome = Arc::new(AtomicU64::new(0));
    let sampler = {
        let (stop, peak_self, peak_chrome) = (stop.clone(), peak_self.clone(), peak_chrome.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                if let Some((pss, _)) = pss_kib(me) {
                    peak_self.fetch_max(pss, Ordering::SeqCst);
                }
                peak_chrome.fetch_max(group_pss_kib(pid).0, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        })
    };
    let forms_before = submissions.load(Ordering::SeqCst);
    let mut warm_samples: std::collections::BTreeMap<&str, Vec<Value>> = Default::default();
    for _ in 0..warm_rounds {
        for (name, input, expect) in &ops {
            let start = Instant::now();
            let result = run(warm.clone(), input.clone()).await;
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let ok = result.as_ref().is_ok_and(|v| v.to_string().contains(expect));
            warm_samples.entry(name).or_default().push(json!({"ms": ms, "ok": ok}));
        }
    }
    stop.store(true, Ordering::SeqCst);
    sampler.join().ok();
    let forms = submissions.load(Ordering::SeqCst) - forms_before;
    let after_close = {
        run(warm.clone(), json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        pss_kib(me)
    };
    let stats = |samples: &[Value]| {
        let mut ms: Vec<f64> = samples.iter().filter(|s| s["ok"] == true).filter_map(|s| s["ms"].as_f64()).collect();
        ms.sort_by(f64::total_cmp);
        let pick = |q: f64| if ms.is_empty() { None } else { Some(ms[((ms.len() - 1) as f64 * q).round() as usize]) };
        json!({"n": samples.len(), "ok": ms.len(), "p50_ms": pick(0.5), "p95_ms": pick(0.95), "min_ms": ms.first(), "max_ms": ms.last()})
    };
    let report = json!({
        "chrome": std::env::var("DEEPSEEK_CODE_BROWSER_CHROME").ok(),
        "headless": std::env::var(native::HEADLESS_ENV).ok(),
        "cold": {"summary": stats(&cold), "samples": cold},
        "warm": warm_samples.iter().map(|(k, v)| (k.to_string(), json!({"summary": stats(v), "samples": v}))).collect::<serde_json::Map<_, _>>(),
        "form_submissions_in_warm_rounds": forms,
        "memory_kib": {
            "self_before_browser": {"pss": before.0, "swap": before.1},
            "self_idle_with_page": {"pss": idle_self.0, "swap": idle_self.1},
            "self_peak_sampled": peak_self.load(Ordering::SeqCst),
            "self_after_close": after_close.map(|(pss, swap)| json!({"pss": pss, "swap": swap})),
            "chrome_idle": {"pss": idle_chrome.0, "swap": idle_chrome.1, "processes": idle_chrome.2},
            "chrome_peak_sampled": peak_chrome.load(Ordering::SeqCst),
        },
    });
    std::fs::write(&out, serde_json::to_string_pretty(&report)?)?;
    ensure!(forms == warm_rounds, "one submission per form round: {forms}");
    Ok(())
}

/// v2 Task 2 on the fixture site: what the model sees of addresses, field
/// values, sign-in steps and failures.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_privacy_sign_in_and_outcomes() -> Result<()> {
    use deepseek_code_vault::{Entry, Fields, Vault, Zeroizing};
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2", &input, false, None).await }
    };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };

    // Addresses: business parameters and routes stay, credentials never show,
    // in results, page state, logs, failures and spill files alike.
    let url = site.url("/sensitive?q=rust&page=2&session=SECRETSESSION42&code=SECRETCODE1&state=SECRETSTATE1#access_token=SECRETFRAG9");
    let seen = run(json!({"code":"await page.goto(browserUse.args.url); const href = await page.url(); console.log(href); return {href, inPage: await page.evaluate(() => location.href), state: await browserUse.getBrowserState(), zbig: 'x'.repeat(5000) + href}",
        "args":{"url":url}})).await;
    let seen = text(&seen);
    println!("{}", &seen[..seen.len().min(900)]);
    ensure!(!seen.contains("SECRET"), "no secret in the result: {seen}");
    ensure!(seen.contains("q=rust&page=2"), "business parameters stay");
    ensure!(seen.contains("session={browser.env.session}"), "the session became a variable");
    let spill = seen.split_once("full output: ").map(|(_, p)| p.trim_end_matches(']').to_owned()).context("spilled")?;
    let saved = std::fs::read_to_string(&spill)?;
    let leak: Vec<_> = saved.match_indices("SECRET").map(|(i, _)| &saved[i.saturating_sub(120)..(i + 40).min(saved.len())]).collect();
    ensure!(leak.is_empty(), "nor in the spill file: {leak:?}");
    let failed = text(&run(json!({"code":"await page.click('#broken'); await page.click('#missing', {timeout: 300})","ensure_page":false})).await);
    ensure!(!failed.contains("SECRET") && failed.contains("NOT_DISPATCHED"), "{failed}");
    // The variable takes the real value back to the same page, nowhere else.
    let back = run(json!({"code":"await page.goto(browserUse.args.url); return await page.evaluate(() => new URLSearchParams(location.search).get('session') === 'SECRETSESSION42')",
        "args":{"url":site.url("/sensitive?q=go&page=3&session={browser.env.session}")},"ensure_page":false})).await;
    ensure!(text(&back) == "true", "{}", text(&back));
    let elsewhere = text(&run(json!({"code":"await page.goto(browserUse.args.url)",
        "args":{"url":site.other_url("/sensitive?session={browser.env.session}")},"ensure_page":false})).await);
    ensure!(elsewhere.contains("VARIABLE_MISUSE") && !elsewhere.contains("SECRET"), "{elsewhere}");

    // A typed value never names its field in the page state.
    let named = text(&run(json!({"code":"await page.goto(browserUse.args.url); await page.evaluate(() => { const i = document.createElement('input'); i.id = 'bare'; document.body.prepend(i); }); await page.fill('#bare', 'typed-private-value'); return await browserUse.getBrowserState({includeElements:true})",
        "args":{"url":site.url("/form")},"ensure_page":false})).await);
    ensure!(named.contains("\"elements\"") && !named.contains("typed-private-value"), "{named}");

    // Sign-in steps, as fixed words, without a model reading the page.
    let state = |code: &'static str| {
        let run = &run;
        async move { text(&run(json!({"code": format!("{code}; return await browserUse.signInState()"), "ensure_page": false})).await) }
    };
    let s = text(&run(json!({"code":"await page.goto(browserUse.args.url); return await browserUse.signInState()","args":{"url":site.url("/login")},"ensure_page":false})).await);
    ensure!(s.contains("account_required"), "{s}");
    let s = state("await page.fill('#account', 'alice'); await page.click('#next'); await page.locator('#password').waitFor()").await;
    ensure!(s.contains("password_required"), "{s}");
    let s = state("await page.fill('#password', 'wrong'); await page.click('#signin'); await page.locator('[role=alert]').waitFor()").await;
    ensure!(s.contains("credentials_rejected"), "{s}");
    let s = state("await page.fill('#password', 'right-pass'); await page.click('#signin'); await page.locator('.digit').first().waitFor()").await;
    ensure!(s.contains("sms_verification_required"), "six boxes and a phone: {s}");
    let s = state("for (let i = 0; i < 6; i++) await page.locator('.digit').nth(i).fill('9'); await page.click('#verify'); await page.locator('[role=alert]').waitFor()").await;
    ensure!(s.contains("verification_rejected"), "{s}");
    let s = text(&run(json!({"code":"await page.goto(browserUse.args.url).catch(() => {}); return await browserUse.signInState()","args":{"url":site.url("/challenge")},"ensure_page":false})).await);
    ensure!(s.contains("human_verification_required"), "{s}");
    let s = text(&run(json!({"code":"await page.goto(browserUse.args.url); return await browserUse.signInState()","args":{"url":site.url("/list")},"ensure_page":false})).await);
    ensure!(s.contains("sign_in_form_not_detected"), "never 'signed in' from a missing form: {s}");

    // A Vault call reports where the sign-in stands, and nothing else.
    let vault = Vault::open(&root)?;
    vault.initialize(Some("fixture passphrase"))?;
    vault.save(
        &Entry { name: "site".into(), fields: vec!["user".into()], enabled: true, ..Entry::default() },
        &Fields::from([("user".into(), Zeroizing::new("alice".to_owned()))]),
    )?;
    let vaulted = crate::tools::vault::scope(Some(vault), async {
        run(json!({"code":"await page.goto(browserUse.args.url); await page.fill('#account', browserUse.args.u); await page.click('#next'); await page.locator('#password').waitFor()",
            "args":{"url":site.url("/login"),"u":"vault://site/user"},"ensure_page":false})).await
    })
    .await;
    let vaulted = text(&vaulted);
    println!("{vaulted}");
    ensure!(vaulted.contains("Sign-in state: password_required") && !vaulted.contains("alice"), "{vaulted}");
    ensure!(site.count("login") == 5, "each step was sent once: {}", site.count("login"));

    // A read that fails is a read failure, not an unknown outcome.
    let read = run(json!({"code":"return await page.locator('#nothing').textContent({timeout: 300})","ensure_page":false})).await;
    let read_text = text(&read);
    ensure!(read.as_ref().err().is_some_and(|e| classify_failure(e).is_none()) && read_text.contains("READ_FAILED"), "{read_text}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}

/// v2 Task 3 through the Browser tool: a compact snapshot with references,
/// a frame of another site acted on by reference, nothing secret shown.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_snapshot_refs_and_frames() -> Result<()> {
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2s", &input, false, None).await }
    };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };
    let snap = text(&run(json!({"code":"await page.goto(browserUse.args.url); await page.click('#cancel'); await page.evaluate(() => { const p = document.createElement('p'); p.textContent = 'Your token: sk-live-PAGETOKEN12345 (keep it safe)'; document.querySelector('main').append(p); }); return await browserUse.snapshot()",
        "args":{"url":site.url("/checkout")}})).await);
    println!("{snap}");
    ensure!(!snap.contains("FIXTURESECRET") && !snap.contains("PAGETOKEN"), "{snap}");
    ensure!(snap.contains("Your token: [hidden] (keep it safe)"), "{snap}");
    ensure!(snap.contains("frame \"Terms\" (other site):"), "{snap}");
    let agree = snap
        .lines()
        .find(|l| l.contains("checkbox \"I agree to the terms\""))
        .and_then(|l| l.trim().split(' ').next())
        .context("a reference for the terms box")?
        .to_owned();
    let done = text(&run(json!({"code": format!("await page.check('{agree}'); return await page.frameLocator('#terms').locator('#terms-state').textContent()"), "ensure_page": false})).await);
    ensure!(done.contains("agreed"), "{done}");
    // A reference whose element is gone is refused, and nothing is done.
    let stale = text(&run(json!({"code": format!("await page.goto(browserUse.args.url); await page.click('{agree}')"), "args":{"url":site.url("/checkout")}, "ensure_page": false})).await);
    ensure!(stale.contains("STALE_REF") && stale.contains("NOT_DISPATCHED"), "{stale}");
    ensure!(site.count("order") == 0);
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}


/// v2 Task 5: compact results by default, more on request, and diagnostics
/// that count without keeping page content.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_compact_output_and_stats() -> Result<()> {
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2c", &input, false, None).await }
    };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };
    // The first call names the new binding once; later calls only answer.
    let first = text(&run(json!({"code":"await page.goto(browserUse.args.url)","args":{"url":site.url("/form")}})).await);
    ensure!(first.starts_with("Task binding: bound") && first.ends_with("\nOK"), "{first}");
    let plain = text(&run(json!({"code":"await page.fill('#name', 'x')","ensure_page":false})).await);
    ensure!(plain == "OK", "{plain}");
    let title = text(&run(json!({"code":"return await page.title()","ensure_page":false})).await);
    ensure!(title == "Contact form", "{title}");
    let data = text(&run(json!({"code":"return {a: 1, b: 'two'}","ensure_page":false})).await);
    ensure!(data == r#"{"a":1,"b":"two"}"#, "{data}");
    let missing = text(&run(json!({"code":"await page.click('#missing', {timeout: 300})","ensure_page":false})).await);
    ensure!(missing.starts_with("NOT_DISPATCHED (not_found): click: ") && !missing.contains("run_script") && !missing.contains("Task binding"), "{missing}");
    let normal = text(&run(json!({"code":"return 1","ensure_page":false,"output":"normal"})).await);
    ensure!(normal.contains("run_script OK") && normal.contains("Task binding: bound") && !normal.contains("steps"), "{normal}");
    let debug = text(&run(json!({"code":"return 1","ensure_page":false,"output":"debug"})).await);
    ensure!(debug.contains("run_script OK") && debug.contains("stats:") && debug.contains("browser_steps"), "{debug}");
    let help = text(&run(json!({"code":"return browserUse.help('frames')","ensure_page":false})).await);
    ensure!(help.contains("frameLocator") && help.contains("other site"), "{help}");
    let table = crate::tools::browser_stats(&root, Some("live-v2c"), false)?;
    println!("{table}");
    ensure!(table.contains("Tool calls") && table.contains("Browser diagnostics"), "{table}");
    let stats: Value = serde_json::from_str(&crate::tools::browser_stats(&root, None, true)?)?;
    ensure!(stats["tool_calls"].as_u64() == Some(8), "{stats}");
    ensure!(stats["failed_calls"].as_u64() == Some(1) && stats["page"]["browser_steps"].as_u64() == Some(4), "{stats}");
    ensure!(!serde_json::to_string(&stats)?.contains("form"), "no addresses or content: {stats}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}

/// v2 Task 6 through the Browser tool: a persistent profile keeps a sign-in
/// across close, the session remembers its choice, `dcl browser profiles`
/// lists it, and deletion waits for an explicit request.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_profiles_through_the_tool() -> Result<()> {
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2p", &input, false, None).await }
    };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };
    let set = text(&run(json!({"code":"await page.goto(browserUse.args.url); return (await browserUse.status()).profile","args":{"url":site.url("/cookie/set")},"profile":"shop"})).await);
    ensure!(set.ends_with("shop"), "{set}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    let back = text(&run(json!({"code":"await page.goto(browserUse.args.url); return await page.textContent('#cookie')","args":{"url":site.url("/cookie/get")}})).await);
    ensure!(back == "persisted", "the profile kept the cookie: {back}");
    let mismatch = text(&run(json!({"code":"return 1","profile":"temporary"})).await);
    ensure!(mismatch.contains("PROFILE_MISMATCH"), "{mismatch}");
    let listed = crate::tools::browser_profiles(&root, false)?;
    ensure!(listed.contains("shop") && listed.contains("in use"), "{listed}");
    ensure!(crate::tools::browser_delete_profile(&root, "shop").is_err(), "not while in use");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    crate::tools::browser_delete_profile(&root, "shop")?;
    ensure!(!crate::tools::browser_profiles(&root, false)?.contains("shop"));
    Ok(())
}

/// v2 Task 7 through the Browser tool: screenshots taken in a call come back
/// as images only when asked for, and page events are readable.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_attachments_and_events() -> Result<()> {
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2e", &input, false, None).await }
    };
    let plain = run(json!({"code":"await page.goto(browserUse.args.url); await page.screenshot(); return 1","args":{"url":site.url("/form")}})).await?;
    ensure!(plain.is_string(), "no images unless asked: {plain}");
    let shown = run(json!({"code":"await page.screenshot(); await page.locator('#name').screenshot(); await page.screenshot(); return 1","ensure_page":false,"attach_images":true})).await?;
    let images = shown["__browser_images"].as_array().cloned().unwrap_or_default();
    ensure!(images.len() == 2, "the last two screenshots: {shown}");
    ensure!(images.iter().all(|i| i["mimeType"] == "image/png"), "{shown}");
    // A path a script returns is never read as an image.
    let returned = run(json!({"code":"return {path: '/etc/hostname'}","ensure_page":false,"attach_images":true})).await?;
    ensure!(returned.is_string(), "{returned}");
    let events = run(json!({"code":"await page.evaluate(() => console.log('ready')); return (await browserUse.events({types: ['console']})).events.map(e => e.text)","ensure_page":false})).await?;
    ensure!(events.as_str().unwrap_or_default().contains("ready"), "{events}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}

/// v2 Task 7: the person's `dcl browser extensions` settings reach a
/// persistent profile's browser, scripts open the extension's pages, and
/// Vault values stay out of a browser with an extension that is not trusted.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_extensions_through_the_tool() -> Result<()> {
    use deepseek_code_vault::{Entry, Fields, Vault, Zeroizing};
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let ext = tmp.path().join("notes");
    std::fs::create_dir_all(&ext)?;
    for entry in std::fs::read_dir(browser_fixtures::extension_dir("notes"))?.flatten() {
        std::fs::copy(entry.path(), ext.join(entry.file_name()))?;
    }
    let added = crate::tools::browser_extensions(&root, "add", Some("ext"), Some(ext.to_str().unwrap()), false)?;
    ensure!(added.contains("Added the extension"), "{added}");
    let listed = crate::tools::browser_extensions(&root, "list", Some("ext"), None, false)?;
    ensure!(listed.contains("extensions on") && listed.contains("(on)"), "{listed}");
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2x", &input, false, None).await }
    };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };
    let note = text(&run(json!({"code":"const list = await browserUse.extensions(); await browserUse.openExtensionPage({id: list.extensions[0].id}); await page.fill('#note', 'kept'); await page.click('#save'); await page.getByText('saved: kept').waitFor(); return list.extensions[0].name","profile":"ext"})).await);
    ensure!(note.ends_with("Fixture Notes"), "{note}");
    let vault = Vault::open(&root)?;
    vault.initialize(Some("fixture passphrase"))?;
    vault.save(
        &Entry { name: "login".into(), fields: vec!["token".into()], enabled: true, ..Entry::default() },
        &Fields::from([("token".into(), Zeroizing::new("fixture-secret".to_owned()))]),
    )?;
    let refused = crate::tools::vault::scope(Some(vault), async {
        text(&run(json!({"code":"await page.goto(browserUse.args.url); await page.fill('#name', browserUse.args.t)","args":{"url":site.url("/form"),"t":"vault://login/token"},"ensure_page":false})).await)
    })
    .await;
    ensure!(refused.contains("VAULT_EXTENSIONS") && refused.contains("Fixture Notes") && !refused.contains("fixture-secret"), "{refused}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    let off = crate::tools::browser_extensions(&root, "off", Some("ext"), None, false)?;
    ensure!(off.contains("without extensions"), "{off}");
    let none = text(&run(json!({"code":"return (await browserUse.extensions()).available","profile":"ext"})).await);
    ensure!(none.ends_with("false"), "{none}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}
