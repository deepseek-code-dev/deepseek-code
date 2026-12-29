//! Waiting for several outcomes at once, clicking and observing, and page
//! diffs, against a real Chrome. Ignored by default; run with `--ignored` as
//! a non-root user with a display.

use browser_use_rs::script::{run, PageSlot, ScriptFailure};
use browser_use_rs::{ControlledPage, LaunchOptions};
use deepseek_code_toolscript::Cancellation;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

async fn slot(dir: &std::path::Path) -> PageSlot {
    let options = LaunchOptions::discover().expect("Chrome must be available for live tests");
    let page = ControlledPage::launch(&options, dir.join("profile"), dir.join("shots"))
        .await
        .expect("launch");
    Arc::new(tokio::sync::Mutex::new(Some(page)))
}

async fn script(slot: &PageSlot, code: &str, args: Value) -> Result<Value, ScriptFailure> {
    run(slot.clone(), code, args, Duration::from_secs(60), Cancellation::new())
        .await
        .map(|done| done.result)
}

async fn close(slot: PageSlot) {
    if let Some(page) = slot.lock().await.take() {
        page.close().await;
    }
}

const ANY: &str = r#"await page.fill('#account', 'alice');
await page.click('#next');
return await page.waitForAny([
  { type: 'password' },
  { type: 'verification-code' },
  { type: 'error' },
  { type: 'navigation' },
  { text: 'Signed in', as: 'signed-in' },
], { timeout: 10000 });"#;

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_observe_wait_for_any_returns_the_first_outcome() {
    let site = browser_fixtures::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let cases = [
        ("password", 650, "password"),
        ("code", 250, "verification-code"),
        ("failed", 450, "error"),
        ("done", 350, "signed-in"),
        ("navfail", 300, "navigation"),
    ];
    for (to, after, expected) in cases {
        script(
            &slot,
            "await page.goto(browserUse.args.url); return 1",
            json!({"url": site.url(&format!("/random-login?to={to}&after={after}"))}),
        )
        .await
        .unwrap();
        let started = Instant::now();
        let out = script(&slot, ANY, json!({})).await.unwrap();
        let took = started.elapsed();
        assert_eq!(out["matched"], expected, "{to}: {out}");
        // Returned as soon as the state showed, not after the 10 s budget.
        assert!(
            took < Duration::from_millis(after + 1500),
            "{to} took {took:?} for a change after {after} ms"
        );
    }
    // Nothing happens: a bounded timeout that names the conditions.
    script(
        &slot,
        "await page.goto(browserUse.args.url); return 1",
        json!({"url": site.url("/list")}),
    )
    .await
    .unwrap();
    let started = Instant::now();
    let failed = script(
        &slot,
        "return await page.waitForAny([{ type: 'password' }, { selector: '#nope' }], { timeout: 700 })",
        json!({}),
    )
    .await
    .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(failed.to_string().contains("none of [password, selector:#nope]"), "{failed}");
    close(slot).await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_visible_login_locators_filter_before_resolution() {
    let site = browser_fixtures::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let out = script(
        &slot,
        r#"await page.goto(browserUse.args.url);
        if (!(await page.url()).startsWith(browserUse.args.origin)) throw Error('wrong site');
        await page.evaluate(() => {
          document.body.innerHTML = `<div role=dialog hidden><input type=password></div>
            <div role=dialog id=box><input type=password hidden><input type=password id=shown>
              <input type=password style="visibility:hidden"><a hidden id="literal:visible" data-x="a,:visible">hidden</a>
              <div id=host></div></div>`;
          document.querySelector('#host').attachShadow({mode:'open'}).innerHTML = '<button hidden>no</button><button>yes</button>';
        });
        const box = page.locator('[role=dialog]:visible');
        const field = box.locator('input[type=password]:visible');
        await field.fill('test');
        await expect(field).toHaveCount(1);
        await expect(page.locator('button:visible')).toHaveText('yes');
        await page.waitForAny([{selector: 'input:visible'}]);
        return [await field.getAttribute('id'), await page.locator('input').count(),
          await page.locator('input:visible, a').count(), await page.locator('a:visible').count(),
          await page.locator('#literal\\:visible').count(), await page.locator('[data-x="a,:visible"]').count(),
          await page.locator(':is(input,a):visible').first().getAttribute('id')];"#,
        json!({"url": site.url("/login"), "origin": site.url("/")}),
    )
    .await
    .unwrap();
    assert_eq!(out, json!(["shown", 4, 2, 0, 1, 1, "shown"]));
    let bad = script(
        &slot,
        "return await page.locator('[:visible').count()",
        json!({}),
    )
    .await
    .unwrap_err();
    assert!(bad.to_string().contains("invalid_selector"), "{bad}");
    close(slot).await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_browser_rejection_is_not_a_bad_password() {
    let site = browser_fixtures::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let out = script(
        &slot,
        r#"await page.goto(browserUse.args.url);
        await page.evaluate(() => {
          document.title = 'Console';
          document.body.innerHTML = '<h1>Couldn’t sign you in</h1><div hidden>This browser or app may not be secure.</div>';
        });
        const before = await browserUse.signInState();
        await page.evaluate(() => { document.querySelector('div').hidden = false; });
        const {matched} = await page.waitForAny([{type:'verification-code'}, {type:'error'}, {type:'password'}], {timeout:1500});
        const after = await browserUse.signInState();
        await page.evaluate(() => { document.body.innerHTML = '<p role=alert>无法登录。此浏览器或应用可能不安全。</p>'; });
        return [before, matched, after, await browserUse.signInState()];"#,
        json!({"url": site.url("/login")}),
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        json!([
            "sign_in_form_not_detected",
            "error",
            "browser_rejected",
            "browser_rejected"
        ])
    );
    close(slot).await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_observe_click_and_diff() {
    let site = browser_fixtures::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let first = script(
        &slot,
        "await page.goto(browserUse.args.url); return await browserUse.snapshot()",
        json!({"url": site.url("/login")}),
    )
    .await
    .unwrap();
    let first = first.as_str().unwrap().to_owned();
    assert!(first.contains("Sign-in: account_required"), "{first}");
    // Nothing changed: a diff says so in one line, at once.
    let started = Instant::now();
    let same = script(&slot, "return await browserUse.observe({ timeout: 600 })", json!({}))
        .await
        .unwrap();
    assert_eq!(same, json!("OK · unchanged"));
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(
        script(&slot, "return await browserUse.snapshot({ mode: 'diff' })", json!({}))
            .await
            .unwrap(),
        json!("OK · unchanged")
    );
    let reference = |snap: &str, pattern: &str| {
        snap.lines()
            .find(|l| l.contains(pattern))
            .and_then(|l| l.trim().split(' ').next())
            .unwrap()
            .to_owned()
    };
    let account = reference(&first, "textbox \"Email or phone\"");
    let next = reference(&first, "button \"Continue\"");
    let diff = script(
        &slot,
        &format!("await page.fill('{account}', 'alice'); return await page.clickAndObserve('{next}')"),
        json!({}),
    )
    .await
    .unwrap();
    let diff = diff.as_str().unwrap();
    println!("{diff}");
    assert!(diff.starts_with("Clicked."), "{diff}");
    assert!(diff.contains("Title: \"Enter your password\""), "{diff}");
    assert!(diff.contains("Sign-in: password_required"), "{diff}");
    assert!(diff.contains("Removed:") && diff.contains(&format!("{account}, {next}")), "{diff}");
    assert!(diff.contains("textbox \"Password\" = \"\""), "{diff}");
    assert!(!diff.contains("Email or phone"), "only the changes: {diff}");
    assert_eq!(site.count("login"), 1, "one click, sent once");
    // A wrong password: the error shows as an added alert.
    let pass = reference(diff, "textbox \"Password\"");
    let sign = reference(diff, "button \"Sign in\"");
    let wrong = script(
        &slot,
        &format!("await page.fill('{pass}', 'wrong'); return await page.clickAndObserve('{sign}')"),
        json!({}),
    )
    .await
    .unwrap();
    let wrong = wrong.as_str().unwrap();
    assert!(wrong.contains("Sign-in: credentials_rejected"), "{wrong}");
    assert!(wrong.contains("alert \"Incorrect password\""), "{wrong}");
    assert!(!wrong.contains("wrong"), "{wrong}");
    // Another document: the whole page again.
    let moved = script(
        &slot,
        "await page.goto(browserUse.args.url); return await browserUse.snapshot({ mode: 'diff' })",
        json!({"url": site.url("/list")}),
    )
    .await
    .unwrap();
    assert!(moved.as_str().unwrap().starts_with("New document; the whole page:"), "{moved}");
    close(slot).await;
}
