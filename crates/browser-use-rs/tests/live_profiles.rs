//! Persistent named profiles, their locks and the page lifecycle (status,
//! closeTab, detach), against a real Chrome. Ignored by default; run with
//! `--ignored` as a non-root user with a display.

use browser_use_rs::script::{run, ScriptFailure};
use browser_use_rs::session::{self, Opener, Paths, ProfileChoice};
use browser_use_rs::LaunchOptions;
use deepseek_code_toolscript::Cancellation;
use serde_json::{json, Value};
use std::time::Duration;

async fn script(controller: &session::NativeSession, code: &str, args: Value) -> Result<Value, ScriptFailure> {
    run(controller.slot.clone(), code, args, Duration::from_secs(60), Cancellation::new())
        .await
        .map(|done| done.result)
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_profiles_keep_sign_ins_and_are_used_once() {
    let site = browser_fixtures::start();
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let paths = |s: &str| Paths::new(&state, &dir.path().join("shots"), s);
    let opener = Opener::Launch(LaunchOptions::discover().unwrap());
    let work = || Some(ProfileChoice::Named("work".into()));

    // Session A signs in (a cookie) with the persistent profile "work".
    let a = session::open(&paths("A"), "A").unwrap();
    a.ensure_page_with(&opener, work()).await.unwrap();
    script(&a, "await page.goto(browserUse.args.url); return 1", json!({"url": site.url("/cookie/set")}))
        .await
        .unwrap();
    let status = script(&a, "return await browserUse.status()", json!({})).await.unwrap();
    assert_eq!(status["profile"], "work", "{status}");
    assert_eq!(status["browser"], "started by this task");
    // Another task cannot open the same profile meanwhile.
    let b = session::open(&paths("B"), "B").unwrap();
    let busy = b.ensure_page_with(&opener, work()).await.unwrap_err();
    assert!(busy.to_string().contains("PROFILE_BUSY"), "{busy:#}");
    let listed = session::list_profiles(&paths("x"));
    assert!(listed.iter().any(|p| p.name == "work" && p.in_use), "{listed:?}");
    assert!(session::delete_profile(&paths("x"), "work").is_err(), "in use: not deleted");
    // A live page with another profile is kept; the call is refused.
    let other = a
        .ensure_page_with(&opener, Some(ProfileChoice::Temporary))
        .await
        .unwrap_err();
    assert!(other.to_string().contains("PROFILE_MISMATCH"), "{other:#}");
    // Closing keeps the profile: the next page (same saved choice) still has the cookie.
    script(&a, "await browserUse.close({}); return 1", json!({})).await.unwrap();
    assert!(state.join("profiles/work").is_dir());
    a.ensure_page_with(&opener, None).await.unwrap();
    let kept = script(&a, "await page.goto(browserUse.args.url); return await page.textContent('#cookie')", json!({"url": site.url("/cookie/get")}))
        .await
        .unwrap();
    assert_eq!(kept, json!("persisted"));
    // A temporary profile starts empty, in a separate browser.
    b.ensure_page_with(&opener, Some(ProfileChoice::Temporary)).await.unwrap();
    let fresh = script(&b, "await page.goto(browserUse.args.url); return await page.textContent('#cookie')", json!({"url": site.url("/cookie/get")}))
        .await
        .unwrap();
    assert_eq!(fresh, json!("none"));
    // Lifecycle: an own browser cannot be detached from; its only tab closes the page.
    let detach = script(&b, "await browserUse.detach()", json!({})).await.unwrap_err();
    assert!(detach.to_string().contains("not_allowed"), "{detach}");
    // Each closeTab closes one tab of this task's browser; the last one ends the page.
    let mut closed = Value::Null;
    for _ in 0..4 {
        closed = script(&b, "return await browserUse.closeTab()", json!({})).await.unwrap();
        if closed["closed"] == "page" {
            break;
        }
        assert_eq!(closed["closed"], "tab");
    }
    assert_eq!(closed["closed"], "page");
    assert!(!b.has_live_page().await);
    // Migrate a stopped profile to a new shared root, without copying live locks.
    script(&a, "await browserUse.close({}); return 1", json!({})).await.unwrap();
    assert!(!a.has_live_page().await);
    assert!(session::list_profiles(&paths("x")).iter().any(|p| p.name == "work" && !p.in_use));
    let shared = dir.path().join("shared");
    let profiles = shared.join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::rename(state.join("profiles/work"), profiles.join("work")).unwrap();
    let migrated = paths("C").with_profiles(profiles.clone());
    let c = session::open(&migrated, "C").unwrap();
    let cli = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_browser-use"))
            .env("BROWSER_USE_HOME", &shared)
            .env_remove("DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT")
            .args(args)
            .args(["--session", "work"])
            .output()
            .unwrap()
    };
    let start = cli(&["start", "--headless"]);
    assert!(start.status.success(), "{start:?}");
    let read = cli(&[
        "run",
        "--compact",
        "--arg",
        &format!("url={}", site.url("/cookie/get")),
        "-e",
        "await page.goto(browserUse.args.url); return await page.textContent('#cookie')",
    ]);
    let blocked = c.ensure_page_with(&opener, work()).await;
    let stopped = cli(&["stop"]);
    assert!(stopped.status.success(), "{stopped:?}");
    assert_eq!(
        String::from_utf8_lossy(&read.stdout).trim(),
        "persisted",
        "{read:?}"
    );
    assert!(blocked.unwrap_err().to_string().contains("PROFILE_BUSY"));
    assert!(profiles.join("work").is_dir());
    session::delete_profile(&migrated, "work").unwrap();
    assert!(!profiles.join("work").exists());
    assert!(ProfileChoice::parse("../etc").is_err());
}
