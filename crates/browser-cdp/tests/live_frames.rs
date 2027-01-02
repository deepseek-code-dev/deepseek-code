//! Frames from other sites (their own process), nested and replaced frames,
//! against a real Chrome. Ignored by default; run with `--ignored` as a
//! non-root user with a display (Xvfb counts).

use browser_cdp::{ControlledPage, LaunchOptions, OpError};
use serde_json::{json, Value};
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(60);

async fn page(dir: &std::path::Path) -> ControlledPage {
    let options = LaunchOptions::discover().expect("Chrome must be available for live tests");
    ControlledPage::launch(&options, dir.join("profile"), dir.join("shots"))
        .await
        .expect("launch")
}

fn chain(frames: &[&str]) -> Value {
    Value::Array(frames.iter().map(|f| json!({"selector": f})).collect())
}

async fn in_frames(page: &mut ControlledPage, frames: &[&str], op: &str, mut args: Value) -> Result<Value, OpError> {
    args["frames"] = chain(frames);
    page.run(op, &args, BUDGET).await
}

/// The browser really put the frame of the other site in its own process:
/// the page's own CDP session cannot make a world in it.
async fn is_out_of_process(page: &mut ControlledPage) -> bool {
    let targets = page.run("frames", &json!({}), BUDGET).await.unwrap();
    targets
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["process"] == "own")
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_frames_cross_site_nested_and_replaced() {
    let site = browser_test_site::start();
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path()).await;

    // Same-site frame A holds cross-site frame B.
    page.run("goto", &json!({"url": site.url("/nested")}), BUDGET)
        .await
        .unwrap();
    in_frames(&mut page, &["#a", "#b"], "fill", json!({"selector": "#b-input", "value": "hello"}))
        .await
        .unwrap();
    in_frames(&mut page, &["#a", "#b"], "click", json!({"selector": "#b-go"}))
        .await
        .unwrap();
    assert_eq!(
        in_frames(&mut page, &["#a", "#b"], "textContent", json!({"selector": "#b-out"}))
            .await
            .unwrap(),
        json!("B got hello")
    );
    assert!(is_out_of_process(&mut page).await, "frame B must run in its own process");
    // Same-site frame A itself.
    in_frames(&mut page, &["#a"], "fill", json!({"selector": "#a-input", "value": "in a"}))
        .await
        .unwrap();
    assert_eq!(
        in_frames(&mut page, &["#a"], "read", json!({"selector": "#a-input", "what": "inputValue"}))
            .await
            .unwrap(),
        json!("in a")
    );
    // The dynamic frame appears after load, then is replaced.
    in_frames(&mut page, &["#dyn"], "fill", json!({"selector": "#b-input", "value": "dyn"}))
        .await
        .unwrap();
    assert_eq!(
        in_frames(&mut page, &["#dyn"], "textContent", json!({"selector": "#v"}))
            .await
            .unwrap(),
        json!("1")
    );
    page.run("click", &json!({"selector": "#replace"}), BUDGET)
        .await
        .unwrap();
    let mut replaced = Value::Null;
    for _ in 0..40 {
        if let Ok(v) = in_frames(&mut page, &["#dyn"], "textContent", json!({"selector": "#v"})).await {
            replaced = v;
            if replaced == json!("2") {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(replaced, json!("2"));
    page.close().await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_frames_identity_frame_sign_in() {
    let site = browser_test_site::start();
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path()).await;
    for (fail, expected) in [(false, "Signed in as alice"), (true, "Signed out")] {
        let path = if fail { "/xlogin?fail=1" } else { "/xlogin" };
        page.run("goto", &json!({"url": site.url(path)}), BUDGET)
            .await
            .unwrap();
        in_frames(&mut page, &["#identity"], "fill", json!({"selector": "#account", "value": "alice"}))
            .await
            .unwrap();
        in_frames(&mut page, &["#identity"], "click", json!({"selector": "#next"}))
            .await
            .unwrap();
        in_frames(&mut page, &["#identity"], "fill", json!({"selector": "#password", "value": "right-pass"}))
            .await
            .unwrap();
        in_frames(&mut page, &["#identity"], "click", json!({"selector": "#signin"}))
            .await
            .unwrap();
        let wanted = if fail {
            json!({"selector": "#failure"})
        } else {
            json!({"by": {"kind": "text", "value": "Signed in as alice"}})
        };
        page.run("waitFor", &wanted, BUDGET)
            .await
            .unwrap();
        assert_eq!(
            page.run("textContent", &json!({"selector": "#state"}), BUDGET)
                .await
                .unwrap(),
            json!(expected)
        );
        if fail {
            // The identity step is done; the application's sign-in is not.
            let state = page
                .run("signInState", &json!({"timeout": 1000}), BUDGET)
                .await
                .unwrap();
            assert_eq!(state["state"], "authentication_failed", "{state}");
        }
    }
    assert_eq!(site.count("callback"), 2);
    assert_eq!(site.count("auth"), 4);

    // The terms frame of the checkout page, from another site.
    page.run("goto", &json!({"url": site.url("/checkout")}), BUDGET)
        .await
        .unwrap();
    // The purchase dialog is open: the frame behind it cannot be used.
    let blocked = in_frames(&mut page, &["#terms"], "check", json!({"selector": "#agree", "checked": true, "timeout": 1500}))
        .await
        .unwrap_err();
    assert_eq!(blocked.reason(), "covered", "{blocked}");
    assert!(blocked.to_string().contains("dialog"), "{blocked}");
    page.run("click", &json!({"selector": "#cancel"}), BUDGET)
        .await
        .unwrap();
    in_frames(&mut page, &["#terms"], "check", json!({"selector": "#agree", "checked": true}))
        .await
        .unwrap();
    assert_eq!(
        in_frames(&mut page, &["#terms"], "textContent", json!({"selector": "#terms-state"}))
            .await
            .unwrap(),
        json!("agreed")
    );
    page.close().await;
}
