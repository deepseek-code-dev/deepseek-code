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
#[ignore = "needs Chrome"]
async fn live_private_code_confirmation_is_bound_to_the_focused_field() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = LaunchOptions::discover().unwrap();
    options.headless = true;
    let mut page = ControlledPage::launch(
        &options,
        dir.path().join("profile"),
        dir.path().join("shots"),
    )
    .await
    .unwrap();
    // Only this test host grants routes. No DNS, account or certificate needed.
    page.set_grants(browser_use_rs::Grants {
        routes: true,
        ..Default::default()
    });
    let slot = Arc::new(tokio::sync::Mutex::new(Some(page)));
    script(&slot, r#"
        await page.route('https://login.invalid/**', {fulfill:{contentType:'text/html',
          body:'<input autocomplete=one-time-code oninput="window.typed++"><input id=other><script>window.typed=0;document.querySelector("input").focus()</script>'}});
        await page.goto('https://login.invalid/');
    "#, json!({})).await.unwrap();
    {
        let guard = slot.lock().await;
        let page = guard.as_ref().unwrap();
        assert!(!page.enter_otp::<Box<String>>(|_, _| None).await.unwrap());
        assert!(page
            .enter_otp(|_, _| Some(Box::new("abc".to_owned())))
            .await
            .is_err());
        assert!(page
            .enter_otp(|top, field| {
                assert_eq!(top, "https://login.invalid");
                assert_eq!(top, field);
                Some(Box::new("678321".to_owned()))
            })
            .await
            .unwrap());
        assert!(page
            .enter_otp::<Box<String>>(|_, _| panic!())
            .await
            .is_err());
    }
    let result = script(&slot, r#"
        const snap = await browserUse.snapshot();
        return [await page.evaluate(() => [window.typed, document.querySelector('input').value.length]), snap];
    "#, json!({})).await.unwrap();
    assert_eq!(result[0], json!([1, 6]));
    assert!(result[1].as_str().unwrap().contains("[hidden]"));
    assert!(!result.to_string().contains("678321"));
    close(slot).await;
}

#[tokio::test]
#[ignore = "needs Chrome"]
async fn live_login_scoped_wait_and_inspection() {
    let site = browser_test_site::start();
    let idp = browser_test_site::start();
    let dir = tempfile::tempdir().unwrap();
    let mut options = LaunchOptions::discover().unwrap();
    options.headless = true;
    let page = ControlledPage::launch(
        &options,
        dir.path().join("profile"),
        dir.path().join("shots"),
    )
    .await
    .unwrap();
    let slot = Arc::new(tokio::sync::Mutex::new(Some(page)));
    for (url, process) in [(idp.url("/auth"), "page"), (idp.other_url("/auth"), "own")] {
        let result = script(&slot, r##"
            await page.goto(browserUse.args.top);
            await page.evaluate(url => {
              document.body.innerHTML = '<iframe name="outer" style="width:600px;height:350px"></iframe>';
              const frame = document.createElement('iframe');
              frame.name = 'login'; frame.width = 450; frame.height = 225; frame.src = url;
              document.querySelector('iframe').contentDocument.body.append(frame);
            }, browserUse.args.url);
            const wait = type => page.waitForAny([{type}], {frames:'all', timeout:4000});
            const first = await wait('account');
            const outer = page.frame({name:'outer'}), inner = outer.frameLocator('iframe');
            const meta = [await outer.name(), await inner.url(), await inner.title(), await inner.name()];
            const snap = await browserUse.snapshot();
            const state = await browserUse.signInState();
            const account = await page.inspect(first.ref);
            await page.fill(first.ref, 'alice');
            await inner.locator('#next').click();
            const second = await wait('password');
            const pw = await page.inspect(second.ref);
            return [first.frame.length, first.matched, account.actionable, meta, snap.includes('Sign-in: account_required'),
              state, second.matched, pw.input_type, pw.actionable, await browserUse.signInState(),
              (await page.frames()).find(f => f.name() === 'login').isCrossSite()];
        "##, json!({"top": site.url("/list"), "url": url})).await.unwrap();
        assert_eq!(
            result,
            json!([
                2,
                "account",
                true,
                ["outer", url, "Identity", "login"],
                true,
                "account_required",
                "password",
                "password",
                true,
                "password_required",
                process == "own"
            ])
        );
    }
    assert_eq!(idp.count("auth"), 2);
    let result = script(&slot, r##"
        await page.evaluate(() => {
          document.body.innerHTML = `<h1>Sign in</h1><input autocomplete=username id=user>
            <div aria-hidden=true><input type=password tabindex=-1 id=p required value=hiddenExample></div>
            <button id=next onclick="document.querySelector('div').removeAttribute('aria-hidden')">Continue</button>
            <div style="position:relative"><input id=covered><span style="position:absolute;inset:0"></span></div>`;
        });
        const info = await page.locator('#p').inspect();
        const snap = await browserUse.snapshot();
        const covered = await page.inspect('#covered');
        const before = await page.waitForAny([{type:'password'},{type:'account'}]);
        await page.click('#next');
        const both = await browserUse.signInState();
        const pw = await page.inspect('#p');
        await page.evaluate(() => { document.body.innerHTML = '<h2>Verification</h2><input autocomplete=one-time-code value=673429>'; });
        const otp = await page.waitForAny([{type:'verification-code'}], {frames:'all'});
        return [info.visible, info.aria_hidden, info.actionable, info.tab_index, 'value' in info,
          snap.includes('not-actionable'), snap.includes('hiddenExample'), covered.covered, covered.actionable,
          before.matched, both, pw.actionable, otp.matched, await browserUse.signInState(),
          (await browserUse.snapshot()).includes('673429')];
    "##, json!({})).await.unwrap();
    assert_eq!(
        result,
        json!([
            true,
            true,
            false,
            -1,
            false,
            true,
            false,
            true,
            false,
            "account",
            "credentials_required",
            true,
            "verification-code",
            "verification_required",
            false
        ])
    );
    script(&slot, "await page.evaluate(() => { const el = document.querySelector('input'); el.value=''; el.focus(); })", json!({})).await.unwrap();
    // HTTP must not even open the private prompt.
    assert!(slot
        .lock()
        .await
        .as_ref()
        .unwrap()
        .enter_otp::<Box<String>>(|_, _| panic!())
        .await
        .is_err());
    close(slot).await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_observe_wait_for_any_returns_the_first_outcome() {
    let site = browser_test_site::start();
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
    // Text in a frame counts when the frame takes no pointer or an overlay
    // lies on it; a covered password field is still no sign-in step.
    let framed = script(
        &slot,
        r#"await page.evaluate(() => {
          document.body.innerHTML = '<iframe id=quiet style="pointer-events:none" srcdoc="Total 50,501"></iframe>'
            + '<div style="position:relative;width:300px"><iframe id=under srcdoc="Stock 77<input type=password>"></iframe>'
            + '<div style="position:absolute;inset:0"></div></div>';
        });
        const wait = (c, timeout = 3000) => page.waitForAny([c], {frames:'all', timeout});
        const seen = [(await wait({text:'50,501'})).frame.length, (await wait({text:'Stock 77'})).frame.length];
        let covered; try { covered = await wait({type:'password'}, 500); } catch (e) { covered = 'none'; }
        return [seen, covered];"#,
        json!({}),
    )
    .await
    .unwrap();
    assert_eq!(framed, json!([[1, 1], "none"]));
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
    let site = browser_test_site::start();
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
    let site = browser_test_site::start();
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
    let site = browser_test_site::start();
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
