//! Repeatable Browser scenarios on the local fixture site, measured the way the
//! model sees them: how many Browser calls, how many bytes of tool result and
//! how long. Each scenario is written once per API generation, so a later run
//! compares the same pages, inputs and machine.
//!
//! Run (non-root, with a display):
//! `BROWSER_SCENARIOS_OUT=/tmp/scenarios.json cargo test -p deepseek-code-runtime --lib tools::browser::scenarios -- --ignored --nocapture`

use super::*;
use serde_json::{json, Value};
use std::time::Instant;

/// One Browser call as a model would send it.
pub(super) struct Call {
    pub(super) input: Value,
}

fn call(code: &str, args: Value) -> Call {
    Call { input: json!({"code": code, "args": args, "ensure_page": true}) }
}

/// The calls a careful model makes with the API as it stands before v2:
/// learn the page with getBrowserState, act, then look again.
pub(super) fn baseline(site: &browser_test_site::Site) -> Vec<(&'static str, Vec<Call>)> {
    let state = "return await browserUse.getBrowserState({includeElements:true})";
    let mut navigation = vec![call("await page.goto(browserUse.args.url); return await page.title()", json!({"url": site.url("/list")}))];
    for i in 0..10 {
        navigation.push(call(
            "await page.goto(browserUse.args.url); return await page.locator('#selected').textContent()",
            json!({"url": site.url(&format!("/list?order={}", 1001 + i % 2))}),
        ));
        navigation.push(call("await page.goBack(); return await page.title()", json!({})));
    }
    vec![
        (
            "A sign-in (account, password)",
            vec![
                call(&format!("await page.goto(browserUse.args.url); {state}"), json!({"url": site.url("/login")})),
                call("await page.fill('#account', browserUse.args.a); await page.click('#next'); await page.locator('#password').waitFor(); return await browserUse.getBrowserState({includeElements:true})", json!({"a": "alice"})),
                call("await page.fill('#password', browserUse.args.p); await page.click('#signin'); await page.waitForTimeout(1000); return await browserUse.getBrowserState({includeElements:true})", json!({"p": "right-pass"})),
            ],
        ),
        (
            "B multi-step sign-in through a 6-digit code",
            vec![
                call(&format!("await page.goto(browserUse.args.url); {state}"), json!({"url": site.url("/login")})),
                call("await page.fill('#account', browserUse.args.a); await page.click('#next'); await page.locator('#password').waitFor(); return await browserUse.getBrowserState({includeElements:true})", json!({"a": "alice"})),
                call("await page.fill('#password', browserUse.args.p); await page.click('#signin'); await page.waitForTimeout(1000); return await browserUse.getBrowserState({includeElements:true})", json!({"p": "right-pass"})),
                call("const d = browserUse.args.c.split(''); for (let i = 0; i < 6; i++) await page.locator('.digit').nth(i).fill(d[i]); await page.click('#verify'); await page.waitForTimeout(1000); return await page.evaluate(() => document.body.innerText)", json!({"c": "123456"})),
            ],
        ),
        (
            "C contact form with a validation error",
            vec![
                call(&format!("await page.goto(browserUse.args.url); {state}"), json!({"url": site.url("/form")})),
                call("await page.fill('#name', 'Ada'); await page.fill('#email', 'not-an-email'); await page.selectOption('#topic', 'support'); await page.check('#copy'); await page.fill('#message', 'Hello'); await page.click('#send'); await page.waitForTimeout(500); return await page.evaluate(() => document.body.innerText)", json!({})),
                call("await page.fill('#email', 'ada@example.com'); await page.click('#send'); await page.locator('#receipt').waitFor(); return await page.locator('#receipt').textContent()", json!({})),
            ],
        ),
        (
            "D checkout facts and the confirm button",
            vec![
                call(&format!("await page.goto(browserUse.args.url); {state}"), json!({"url": site.url("/checkout")})),
                call("return await page.evaluate(() => [...document.querySelectorAll('dialog input, dialog select')].map(e => ({id: e.id, label: e.labels?.[0]?.innerText, value: e.type === 'checkbox' ? e.checked : e.value, readonly: e.readOnly, disabled: e.disabled})))", json!({})),
                call("return await page.getByRole('button', {name: 'Continue'}).count()", json!({})),
            ],
        ),
        ("E list, detail and back, 21 pages", navigation),
    ]
}

/// The same scenarios as a careful model writes them with the v2 API: one
/// snapshot per page, predictable steps in one call, waits on outcomes
/// instead of sleeps, and only the changes back.
pub(super) fn v2(site: &browser_test_site::Site) -> Vec<(&'static str, Vec<Call>)> {
    let snap = "return await browserUse.snapshot()";
    let navigation = baseline(site).pop().map(|(_, calls)| calls).unwrap_or_default();
    vec![
        (
            "A sign-in (account, password)",
            vec![
                call(&format!("await page.goto(browserUse.args.url); {snap}"), json!({"url": site.url("/login")})),
                call("await page.getByLabel('Email or phone').fill(browserUse.args.a); await page.getByRole('button', {name: 'Continue'}).click(); await page.waitForAny([{type: 'password'}, {type: 'error'}]); await page.getByLabel('Password').fill(browserUse.args.p); return await page.getByRole('button', {name: 'Sign in'}).clickAndObserve()", json!({"a": "alice", "p": "right-pass"})),
            ],
        ),
        (
            "B multi-step sign-in through a 6-digit code",
            vec![
                call(&format!("await page.goto(browserUse.args.url); {snap}"), json!({"url": site.url("/login")})),
                call("await page.getByLabel('Email or phone').fill(browserUse.args.a); await page.getByRole('button', {name: 'Continue'}).click(); await page.waitForAny([{type: 'password'}, {type: 'error'}]); await page.getByLabel('Password').fill(browserUse.args.p); await page.getByRole('button', {name: 'Sign in'}).click(); const next = await page.waitForAny([{type: 'verification-code'}, {type: 'error'}]); if (next.matched !== 'verification-code') return await browserUse.snapshot({mode: 'diff'}); const d = browserUse.args.c.split(''); for (let i = 0; i < 6; i++) await page.getByLabel('Digit ' + (i + 1)).fill(d[i]); return await page.getByRole('button', {name: 'Verify'}).clickAndObserve()", json!({"a": "alice", "p": "right-pass", "c": "123456"})),
            ],
        ),
        (
            "C contact form with a validation error",
            vec![
                call(&format!("await page.goto(browserUse.args.url); {snap}"), json!({"url": site.url("/form")})),
                call("await page.getByLabel('Full name').fill('Ada'); await page.getByLabel('Email').fill('not-an-email'); await page.getByLabel('Topic').selectOption('support'); await page.locator('#copy').check(); await page.getByLabel('Message').fill('Hello'); return await page.getByRole('button', {name: 'Send'}).clickAndObserve()", json!({})),
                call("await page.getByLabel('Email').fill('ada@example.com'); return await page.getByRole('button', {name: 'Send'}).clickAndObserve()", json!({})),
            ],
        ),
        (
            "D checkout facts and the confirm button",
            vec![call(&format!("await page.goto(browserUse.args.url); {snap}"), json!({"url": site.url("/checkout")}))],
        ),
        ("E list, detail and back, 21 pages", navigation),
    ]
}

/// What happened to one scenario.
pub(super) async fn measure(root: &std::path::Path, session: &str, calls: Vec<Call>) -> Value {
    let mut bytes = 0usize;
    let mut failures = 0usize;
    let mut rows = Vec::new();
    let start = Instant::now();
    for (i, Call { input }) in calls.into_iter().enumerate() {
        let one = Instant::now();
        let result = native::execute(root, session, &input, false, None).await;
        let text = match &result {
            Ok(value) => value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()),
            Err(error) => format!("{error:#}"),
        };
        failures += usize::from(result.is_err());
        if std::env::var_os("BROWSER_SCENARIOS_PRINT").is_some() {
            println!("--- {session} call {}:\n{text}", i + 1);
        }
        bytes += text.len();
        rows.push(json!({"call": i + 1, "ok": result.is_ok(), "bytes": text.len(), "ms": one.elapsed().as_millis() as u64}));
    }
    json!({"calls": rows.len(), "bytes": bytes, "failures": failures,
        "ms": start.elapsed().as_millis() as u64, "each": rows})
}

/// Abilities the v2 spec asks for, checked on the fixtures: `true` where the
/// API as it stands does the job in one call.
pub(super) async fn probes(root: &std::path::Path, site: &browser_test_site::Site) -> Value {
    let run = |input: Value| async move { native::execute(root, "probes", &input, false, None).await };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };
    let mut out = serde_json::Map::new();
    // A cross-site sign-in frame (out of process).
    let r = run(json!({"code":"await page.goto(browserUse.args.url); await page.frameLocator('#identity').getByLabel('Account').fill('alice'); return 'filled'","args":{"url":site.url("/xlogin")}})).await;
    out.insert("cross_site_frame_fill".into(), json!({"ok": r.is_ok(), "detail": bounded_text(&text(&r))}));
    // A control inside open shadow DOM.
    let r = run(json!({"code":"await page.goto(browserUse.args.url); await page.getByRole('button', {name: 'Apply'}).click(); return await page.locator('#out').textContent()","args":{"url":site.url("/shadow")}})).await;
    out.insert("shadow_dom_click".into(), json!({"ok": r.as_ref().is_ok_and(|v| v.to_string().contains("applied")), "detail": bounded_text(&text(&r))}));
    // Readonly business fields in the page state.
    let r = run(json!({"code":"await page.goto(browserUse.args.url); return await browserUse.getBrowserState({includeElements:true})","args":{"url":site.url("/checkout")}})).await;
    let shown = text(&r);
    out.insert("state_shows_readonly_price".into(), json!(shown.contains("$99.00")));
    out.insert("state_hides_readonly_api_key".into(), json!(!shown.contains("FIXTURESECRET")));
    // An unlabeled field's typed value used as its name.
    let r = run(json!({"code":"await page.evaluate(() => { const i = document.createElement('input'); i.id = 'bare'; document.body.prepend(i); }); await page.fill('#bare', 'typed-private-value'); return await browserUse.getBrowserState({includeElements:true})","ensure_page":false})).await;
    out.insert("state_hides_typed_values".into(), json!(!text(&r).contains("typed-private-value")));
    // A failure on a page whose address carries credentials.
    let url = site.url("/sensitive?q=rust&page=2&code=SECRETCODE123&state=SECRETSTATE#access_token=SECRETFRAG");
    let r = run(json!({"code":"await page.goto(browserUse.args.url); await page.click('#missing', {timeout: 500})","args":{"url":url}})).await;
    let failure = text(&r);
    out.insert("failure_hides_url_secrets".into(), json!(!failure.contains("SECRET")));
    let r = run(json!({"code":"return await browserUse.getBrowserState()","ensure_page":false})).await;
    let state = text(&r);
    out.insert("state_hides_url_secrets".into(), json!(!state.contains("SECRET")));
    out.insert("state_keeps_business_query".into(), json!(state.contains("page=2") && state.contains("q=rust")));
    // A locator that is not there: a plain failure, not an unknown outcome.
    let r = run(json!({"code":"return await page.locator('#nothing').textContent({timeout: 300})","ensure_page":false})).await;
    out.insert("missing_element_is_not_unknown".into(), json!(r.as_ref().err().is_some_and(|e| classify_failure(e).is_none())));
    // Three buttons named Continue: the failure names the candidates.
    let r = run(json!({"code":"await page.goto(browserUse.args.url); await page.getByRole('button', {name: 'Continue'}).click()","args":{"url":site.url("/checkout")}})).await;
    let ambiguous = text(&r);
    out.insert("ambiguous_lists_candidates".into(), json!(ambiguous.contains("Billing") && ambiguous.contains("Shipping")));
    // A plain successful action and the size of its answer.
    let r = run(json!({"code":"await page.goto(browserUse.args.url); return 'ok'","args":{"url":site.url("/form")}})).await;
    out.insert("plain_success_bytes".into(), json!(text(&r).len()));
    Value::Object(out)
}

fn bounded_text(text: &str) -> String {
    text.chars().take(300).collect()
}

/// The v2 scenarios next to the baseline: same pages and inputs.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a real Chrome and a display"]
async fn scenarios_v2() -> Result<()> {
    let site = browser_test_site::start();
    let tmp = tempfile::tempdir()?;
    let mut report = serde_json::Map::new();
    for (name, calls) in v2(&site) {
        let session = format!("scenario-v2-{}", &name[..1]);
        let measured = measure(tmp.path(), &session, calls).await;
        println!("{name}: {measured}");
        report.insert(name.into(), measured);
        native::execute(tmp.path(), &session, &json!({"code":"await browserUse.close({}); return 1","ensure_page":false}), false, None).await?;
    }
    let probes = probes(tmp.path(), &site).await;
    println!("probes: {probes:#}");
    native::execute(tmp.path(), "probes", &json!({"code":"await browserUse.close({}); return 1","ensure_page":false}), false, None).await?;
    let report = json!({"scenarios": report, "probes": probes, "orders_placed": site.count("order"), "logins": site.count("login")});
    if let Ok(out) = std::env::var("BROWSER_SCENARIOS_V2_OUT") {
        std::fs::write(out, serde_json::to_string_pretty(&report)?)?;
    }
    for (name, measured) in report["scenarios"].as_object().unwrap() {
        ensure!(measured["failures"] == 0, "{name}: every call must succeed: {measured}");
    }
    ensure!(site.count("order") == 0, "no order was placed");
    Ok(())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a real Chrome and a display"]
async fn scenarios_baseline() -> Result<()> {
    let site = browser_test_site::start();
    let tmp = tempfile::tempdir()?;
    let mut report = serde_json::Map::new();
    for (name, calls) in baseline(&site) {
        let session = format!("scenario-{}", &name[..1]);
        let measured = measure(tmp.path(), &session, calls).await;
        println!("{name}: {measured}");
        report.insert(name.into(), measured);
        native::execute(tmp.path(), &session, &json!({"code":"await browserUse.close({}); return 1","ensure_page":false}), false, None).await?;
    }
    let probes = probes(tmp.path(), &site).await;
    println!("probes: {probes:#}");
    native::execute(tmp.path(), "probes", &json!({"code":"await browserUse.close({}); return 1","ensure_page":false}), false, None).await?;
    let report = json!({"scenarios": report, "probes": probes, "orders_placed": site.count("order")});
    if let Ok(out) = std::env::var("BROWSER_SCENARIOS_OUT") {
        std::fs::write(out, serde_json::to_string_pretty(&report)?)?;
    }
    // The scenarios themselves must have worked: every call answered.
    for (name, measured) in report["scenarios"].as_object().unwrap() {
        ensure!(measured["calls"].as_u64() > Some(0), "{name} ran");
        ensure!(measured["failures"] == 0, "{name}: every call must succeed: {measured}");
    }
    ensure!(site.count("order") == 0, "no order was placed by a probe");
    Ok(())
}
