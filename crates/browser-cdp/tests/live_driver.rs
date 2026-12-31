//! Phase A: the native driver against a real Chrome. Ignored by default; run
//! with `--ignored` as a non-root user with a display (Xvfb counts).

mod support;

use browser_cdp::{ControlledPage, LaunchOptions, OpError};
use serde_json::json;
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(60);

async fn page(dir: &std::path::Path) -> ControlledPage {
    let options = LaunchOptions::discover().expect("Chrome must be available for live tests");
    ControlledPage::launch(&options, dir.join("profile"), dir.join("shots"))
        .await
        .expect("launch")
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_driver_form_round_trip() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path()).await;
    let started = std::time::Instant::now();
    page.run("goto", &json!({"url": site.url("/form")}), BUDGET)
        .await
        .unwrap();
    assert_eq!(
        page.run("title", &json!({}), BUDGET).await.unwrap(),
        json!("表单测试")
    );
    let value = "中文 \"引号\"\n第二行";
    // The textarea appears 400 ms after load; fill waits for it.
    page.run(
        "fill",
        &json!({"selector": "#name", "value": value}),
        BUDGET,
    )
    .await
    .unwrap();
    page.run("click", &json!({"selector": "#submit"}), BUDGET)
        .await
        .unwrap();
    page.run("waitFor", &json!({"selector": "#receipt"}), BUDGET)
        .await
        .unwrap();
    let receipt = page
        .run("evaluate", &json!({"source": "id => document.getElementById(id).textContent", "arg": "receipt", "hasArg": true}), BUDGET)
        .await
        .unwrap();
    assert_eq!(receipt, json!(format!("已收到：{value}")));
    assert_eq!(site.count(), 1);
    assert_eq!(*site.last_body.lock().unwrap(), value);
    let shot = page.run("screenshot", &json!({}), BUDGET).await.unwrap();
    let path = shot["path"].as_str().unwrap();
    assert!(std::fs::metadata(path).unwrap().len() > 1000 && shot["width"].as_u64().unwrap() > 100);
    // A second read of the same page, with no reload and no second submission.
    let again = page
        .run("textContent", &json!({"selector": "#receipt"}), BUDGET)
        .await
        .unwrap();
    assert_eq!(again, receipt);
    assert_eq!(site.count(), 1);
    eprintln!("form round trip took {:?}", started.elapsed());
    if let Ok(keep) = std::env::var("BROWSER_NATIVE_EVIDENCE_DIR") {
        let _ = std::fs::copy(path, std::path::Path::new(&keep).join("phase-a-form.png"));
    }
    let pid = page.pid().unwrap();
    page.close().await;
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only checks that the process exists.
        let gone = unsafe { libc::kill(pid as i32, 0) } != 0;
        assert!(gone, "the owned Chrome must be gone after close");
    }
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_driver_actionability_and_failures() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path()).await;
    page.run("goto", &json!({"url": site.url("/form")}), BUDGET)
        .await
        .unwrap();
    let short = |selector: &str| json!({"selector": selector, "timeout": 700});
    let reason = |r: Result<serde_json::Value, OpError>| r.unwrap_err().reason();
    assert_eq!(
        reason(page.run("click", &short(".dup"), BUDGET).await),
        "several_matches"
    );
    let missing = page.run("click", &short("#missing"), BUDGET).await;
    // The message names the page: an error page or a redirect explains more.
    assert!(
        matches!(&missing, Err(OpError::Failed { message, .. }) if message.contains("/form)")),
        "{missing:?}"
    );
    assert_eq!(reason(missing), "not_found");
    assert_eq!(
        reason(page.run("click", &short("#off"), BUDGET).await),
        "disabled"
    );
    assert_eq!(
        reason(page.run("click", &short("[["), BUDGET).await),
        "invalid_selector"
    );
    assert_eq!(
        reason(
            page.run(
                "fill",
                &json!({"selector": "#submit", "value": "x", "timeout": 700}),
                BUDGET
            )
            .await
        ),
        "not_editable"
    );
    assert_eq!(
        reason(
            page.run("goto", &json!({"url": "file:///etc/passwd"}), BUDGET)
                .await
        ),
        "invalid_url"
    );
    assert_eq!(
        reason(
            page.run("goto", &json!({"url": "chrome://settings"}), BUDGET)
                .await
        ),
        "invalid_url"
    );
    assert_eq!(
        reason(page.run("unknown", &json!({}), BUDGET).await),
        "unsupported"
    );
    page.run("goto", &json!({"url": site.url("/covered")}), BUDGET)
        .await
        .unwrap();
    assert_eq!(
        reason(page.run("click", &short("#target"), BUDGET).await),
        "covered"
    );
    // A button that is replaced every 30 ms is still clicked through fresh lookups.
    page.run("goto", &json!({"url": site.url("/swap")}), BUDGET)
        .await
        .unwrap();
    page.run("click", &json!({"selector": "#b"}), BUDGET)
        .await
        .unwrap();
    // Page exceptions are known failures; arguments are never spliced into source.
    let thrown = page
        .run(
            "evaluate",
            &json!({"source": "() => { throw new Error('boom') }"}),
            BUDGET,
        )
        .await;
    assert_eq!(reason(thrown), "page_exception");
    let quoted = "'); alert(1); ('";
    let echoed = page
        .run(
            "evaluate",
            &json!({"source": "x => x", "arg": quoted, "hasArg": true}),
            BUDGET,
        )
        .await
        .unwrap();
    assert_eq!(echoed, json!(quoted));
    // A page promise that never settles is an unknown outcome once the budget runs out.
    let pending = page
        .run(
            "evaluate",
            &json!({"source": "() => new Promise(() => {})"}),
            Duration::from_millis(800),
        )
        .await;
    assert!(matches!(pending, Err(OpError::OutcomeUnknown(_))));
    // The page still answers afterwards.
    assert_eq!(
        page.run("title", &json!({}), BUDGET).await.unwrap(),
        json!("swap")
    );
    assert_eq!(site.count(), 0, "covered or failed clicks must not submit");
    page.close().await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_driver_dialogs_popups_and_downloads() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path()).await;
    page.run("goto", &json!({"url": site.url("/dialogs")}), BUDGET)
        .await
        .unwrap();
    page.run("click", &json!({"selector": "#alert"}), BUDGET)
        .await
        .unwrap();
    page.run("click", &json!({"selector": "#confirm"}), BUDGET)
        .await
        .unwrap();
    // The page still answers after each dialog, because the host closed it.
    assert_eq!(
        page.run("title", &json!({}), BUDGET).await.unwrap(),
        json!("false")
    );
    page.run("click", &json!({"selector": "#prompt"}), BUDGET)
        .await
        .unwrap();
    assert_eq!(
        page.run("title", &json!({}), BUDGET).await.unwrap(),
        json!("null")
    );
    page.run("click", &json!({"selector": "#popup"}), BUDGET)
        .await
        .unwrap();
    page.run("click", &json!({"selector": "#download"}), BUDGET)
        .await
        .unwrap();
    // beforeunload is dismissed, so the page stays and the navigation fails visibly.
    page.run("click", &json!({"selector": "#leave"}), BUDGET)
        .await
        .unwrap();
    let _ = page
        .run(
            "goto",
            &json!({"url": site.url("/form"), "timeout": 3000}),
            BUDGET,
        )
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let notices = page.take_notices();
    let kinds: Vec<_> = notices.iter().map(|n| (n.kind, n.action)).collect();
    eprintln!("notices: {notices:?}");
    assert!(kinds.contains(&("dialog", Some("accepted"))));
    assert_eq!(
        kinds
            .iter()
            .filter(|k| **k == ("dialog", Some("dismissed")))
            .count(),
        3
    );
    assert!(kinds.iter().any(|k| k.0 == "popup"));
    // The controlled page is still the original one and still answers.
    assert!(page
        .run("url", &json!({}), BUDGET)
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .contains("/dialogs"));
    assert!(std::fs::read_dir(dir.path()).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains("file.bin")));
    page.close().await;
}

/// Equal names get a place and an icon's own text, so that the error itself
/// tells which one to pick; different names stay short.
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_driver_tells_equal_matches_apart() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path()).await;
    page.run("goto", &json!({"url": site.url("/form")}), BUDGET)
        .await
        .unwrap();
    let error = |r: Result<serde_json::Value, OpError>| r.unwrap_err().to_string();
    let named = error(
        page.run(
            "click",
            &json!({"selector": ".dup", "timeout": 700}),
            BUDGET,
        )
        .await,
    );
    assert!(
        named.contains("nth=1: button \"B\"") && !named.contains(" at x="),
        "{named}"
    );
    let source = r#"() => { document.body.innerHTML = '<button aria-label=Back style="position:fixed;left:10px;top:20px;width:40px;height:40px">arrow_back</button><button style="position:fixed;left:300px;top:200px;width:80px;height:30px">Back</button>'; }"#;
    page.run("evaluate", &json!({"source": source}), BUDGET)
        .await
        .unwrap();
    let equal = error(
        page.run(
            "click",
            &json!({"selector": "button", "timeout": 700}),
            BUDGET,
        )
        .await,
    );
    assert!(
        equal.contains("nth=0: button \"Back\" showing \"arrow_back\" at x=10 y=20, 40x40")
            && equal.contains("nth=1: button \"Back\" at x=300 y=200, 80x30"),
        "{equal}"
    );
    page.close().await;
}

/// A server that answers only after the navigation command's own limit.
#[tokio::test]
#[ignore = "needs a real Chrome and a display; takes over 30 s"]
async fn live_driver_confirms_a_late_navigation() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/late", listener.local_addr().unwrap());
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let count = count.clone();
            std::thread::spawn(move || {
                let mut head = [0; 2048];
                let read = stream.read(&mut head).unwrap_or(0);
                if head[..read].starts_with(b"GET /late") {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    std::thread::sleep(Duration::from_secs(31));
                }
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<title>late</title>");
            });
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path()).await;
    let started = std::time::Instant::now();
    let opened = page
        .run("goto", &json!({"url": url, "timeout": 45_000}), BUDGET)
        .await;
    eprintln!("late navigation after {:?}: {opened:?}", started.elapsed());
    opened.unwrap();
    assert_eq!(
        page.run("title", &json!({}), BUDGET).await.unwrap(),
        json!("late")
    );
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    page.close().await;
}

/// Reaching a control low in a tall frame scrolls the page around the frame:
/// the click must still land on that control, at once.
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_driver_acts_low_in_a_tall_frame() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path()).await;
    let mut wrong = Vec::new();
    for path in ["/tall-same", "/tall-cross"] {
        page.run("goto", &json!({"url": site.url(path)}), BUDGET).await.unwrap();
        let frames = json!([{"selector": "#f"}]);
        page.run("waitFor", &json!({"selector": "#save", "frames": frames}), BUDGET).await.unwrap();
        for (op, args) in [
            ("click", json!({"selector": "#save", "frames": frames})),
            ("fill", json!({"selector": "#first", "value": "above the view"})),
            ("fill", json!({"selector": "#apt", "value": "12", "frames": frames})),
            ("click", json!({"selector": "#save", "frames": frames})),
            ("elementEvaluate", json!({"selector": "#t", "source": "e => e.textContent", "frames": [{"selector": "#f"}, {"selector": "#hidden"}]})),
            ("click", json!({"selector": "#gone", "frames": frames})),
        ] {
            let started = std::time::Instant::now();
            let result = page.run(op, &args, BUDGET).await;
            let took = started.elapsed();
            eprintln!("{path} {op} {} {took:?} {result:?}", args["selector"]);
            if result.is_err() || took > Duration::from_secs(2) {
                wrong.push(format!("{path} {op} {}: {result:?} in {took:?}", args["selector"]));
            }
            if args["selector"] == "#save" {
                let out = page.run("textContent", &json!({"selector": "#out", "frames": frames}), BUDGET).await.unwrap();
                eprintln!("   clicked: {out}");
                if out.as_str().unwrap().contains("wrong") || !out.as_str().unwrap().contains("save") {
                    wrong.push(format!("{path}: clicked {out}"));
                }
            }
        }
        // A loading layer over the frame takes the click: say so, send nothing.
        page.run("goto", &json!({"url": site.url(path)}), BUDGET).await.unwrap();
        page.run("waitFor", &json!({"selector": "#save", "frames": frames}), BUDGET).await.unwrap();
        page.run("evaluate", &json!({"source": "() => { const d = document.createElement('div'); d.id = 'layer'; d.style = 'position:fixed;inset:0;z-index:99'; document.body.append(d) }"}), BUDGET).await.unwrap();
        let covered = page.run("click", &json!({"selector": "#save", "frames": frames, "timeout": 600}), BUDGET).await;
        if !matches!(&covered, Err(e) if e.reason() == "covered" && e.to_string().contains("div#layer")) {
            wrong.push(format!("{path}: under a layer: {covered:?}"));
        }
        page.run("evaluate", &json!({"source": "() => document.getElementById('layer').remove()"}), BUDGET).await.unwrap();
        // A frame that is replaced while a script still waits in it.
        page.run("evaluate", &json!({"source": "() => { setTimeout(() => document.getElementById('f').remove(), 800) }"}), BUDGET).await.unwrap();
        let started = std::time::Instant::now();
        let result = page.run("elementEvaluate", &json!({"selector": "#save", "frames": frames, "source": "async () => { await new Promise(r => setTimeout(r, 3000)); return 1 }"}), BUDGET).await;
        eprintln!("{path} replaced {:?} {result:?}", started.elapsed());
        if started.elapsed() > Duration::from_secs(5) {
            wrong.push(format!("{path}: a read in a removed frame took {:?}", started.elapsed()));
        }
    }
    page.close().await;
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Going back to an earlier tab puts it in front: a hidden tab answers
/// clicks seconds late and slows its timers.
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_driver_returns_to_a_tab_in_front() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path()).await;
    page.run("goto", &json!({"url": site.url("/tall-same")}), BUDGET).await.unwrap();
    let first = page.target_id().unwrap();
    page.run("newTab", &json!({}), BUDGET).await.unwrap();
    page.run("goto", &json!({"url": site.url("/form")}), BUDGET).await.unwrap();
    page.run("attach", &json!({"targetId": first}), BUDGET).await.unwrap();
    let state = page.run("evaluate", &json!({"source": "() => document.visibilityState"}), BUDGET).await.unwrap();
    let started = std::time::Instant::now();
    page.run("click", &json!({"selector": "#wrong", "frames": [{"selector": "#f"}]}), BUDGET).await.unwrap();
    let took = started.elapsed();
    eprintln!("{state} click {took:?}");
    page.close().await;
    assert_eq!(state, json!("visible"));
    assert!(took < Duration::from_secs(2), "{took:?}");
}

/// Postal, country and coupon codes are ordinary fields, not a sign-in step.
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_driver_tells_ordinary_codes_from_sign_in_codes() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path()).await;
    page.run("goto", &json!({"url": site.url("/form")}), BUDGET).await.unwrap();
    for (label, sign_in) in [
        ("ZIP code", false),
        ("Country code", false),
        ("Coupon code", false),
        ("Code", true),
        ("Verification code", true),
        ("Verification code sent to your area code", true),
    ] {
        page.run("evaluate", &json!({"source": "l => { document.body.innerHTML = '<label for=x></label><input id=x value=12345>'; document.querySelector('label').textContent = l }", "arg": label, "hasArg": true}), BUDGET).await.unwrap();
        let shown = page.run("snapshot", &json!({}), BUDGET).await.unwrap().to_string();
        assert_eq!(shown.contains("verification_required"), sign_in, "{label}: {shown}");
        assert_eq!(shown.contains("12345"), !sign_in, "{label}: {shown}");
    }
    page.close().await;
}
