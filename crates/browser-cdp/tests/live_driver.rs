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
    assert_eq!(
        reason(page.run("click", &short("#missing"), BUDGET).await),
        "not_found"
    );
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
