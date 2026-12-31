//! Phase B: whole scripts in the restricted QuickJS realm against a real Chrome.
//! Ignored by default; run with `--ignored` as a non-root user with a display.

mod support;

use browser_use_rs::script::{run, PageSlot, ScriptFailure};
use browser_use_rs::{ControlledPage, LaunchOptions};
use deepseek_code_toolscript::Cancellation;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

async fn slot(dir: &std::path::Path) -> PageSlot {
    let options = LaunchOptions::discover().expect("Chrome must be available for live tests");
    let page = ControlledPage::launch(&options, dir.join("profile"), dir.join("shots"))
        .await
        .expect("launch");
    Arc::new(tokio::sync::Mutex::new(Some(page)))
}

async fn script(
    slot: &PageSlot,
    code: &str,
    args: Value,
) -> Result<browser_use_rs::script::ScriptRun, ScriptFailure> {
    run(
        slot.clone(),
        code,
        args,
        Duration::from_secs(60),
        Cancellation::new(),
    )
    .await
}

async fn close(slot: PageSlot) {
    if let Some(page) = slot.lock().await.take() {
        page.close().await;
    }
}

const ACCEPTANCE: &str = r#"await page.goto(browserUse.args.url);
const name = page.locator('#name');
await name.fill(browserUse.args.name);
await page.click('#submit');
await page.locator('#receipt').waitFor({ state: 'visible' });
return {
  title: await page.title(),
  receipt: await page.evaluate(id => document.getElementById(id).textContent, 'receipt')
};"#;

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_script_acceptance_and_second_read() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let name = "张三 \"引号\" 'single'\n第二行 `tick` ${x}";
    let done = script(
        &slot,
        ACCEPTANCE,
        json!({"url": site.url("/form"), "name": name}),
    )
    .await
    .unwrap();
    assert_eq!(done.result["title"], "表单测试");
    assert_eq!(done.result["receipt"], json!(format!("已收到：{name}")));
    assert_eq!(site.count(), 1);
    assert_eq!(*site.last_body.lock().unwrap(), name);
    assert_eq!(done.steps, 6);
    // A second call only reads the same page: no reload, no second submission.
    let read = script(&slot, "return {url: await page.url(), receipt: await page.locator('#receipt').textContent(), shot: await page.screenshot()}", json!({}))
        .await
        .unwrap();
    assert!(read.result["url"].as_str().unwrap().ends_with("/form"));
    assert_eq!(read.result["receipt"], done.result["receipt"]);
    assert!(read.result["shot"]["bytes"].as_u64().unwrap() > 1000);
    assert_eq!(site.count(), 1);
    if let Ok(keep) = std::env::var("BROWSER_NATIVE_EVIDENCE_DIR") {
        let _ = std::fs::copy(
            read.result["shot"]["path"].as_str().unwrap(),
            std::path::Path::new(&keep).join("phase-b-acceptance.png"),
        );
    }
    let state = script(
        &slot,
        "return await browserUse.getBrowserState({includeElements: true})",
        json!({}),
    )
    .await
    .unwrap()
    .result;
    assert_eq!(state["title"], "表单测试");
    let elements = state["elements"].as_array().unwrap();
    assert!(
        elements
            .iter()
            .any(|e| e["selector"] == "#submit" && e["role"] == "button" && e["name"] == "提交"),
        "{state}"
    );
    assert!(elements
        .iter()
        .any(|e| e["selector"] == "#name" && e["role"] == "textbox"));
    // A selector from the state works for the next action.
    let off = elements.iter().find(|e| e["disabled"] == true).unwrap();
    let error = script(
        &slot,
        "await page.click(browserUse.args.s, {timeout: 500})",
        json!({"s": off["selector"]}),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("disabled"), "{error}");
    close(slot).await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_script_failures_are_bounded_and_not_replayed() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    script(
        &slot,
        "await page.goto(browserUse.args.url); await page.locator('#name').waitFor();",
        json!({"url": site.url("/form")}),
    )
    .await
    .unwrap();
    // Known failures: the script sees a BrowserError with a reason and can catch it.
    let caught = script(&slot, r#"const out = {};
        for (const [k, sel] of [['two', '.dup'], ['none', '#missing'], ['off', '#off']]) {
          try { await page.click(sel, {timeout: 400}); out[k] = 'clicked'; } catch (e) { out[k] = e.reason; }
        }
        try { await page.evaluate(() => { throw new Error('boom'); }); } catch (e) { out.thrown = e.reason; }
        try { await page.click({matched: 'selector:#name', index: 0}); } catch (e) { out.selector = e.message; }
        try { await page.evaluate(() => outer); } catch (e) { out.closure = e.message; }
        return out;"#, json!({}))
        .await
        .unwrap();
    assert_eq!(caught.result["two"], "several_matches");
    assert_eq!(caught.result["none"], "not_found");
    assert_eq!(caught.result["off"], "disabled");
    let selector = caught.result["selector"].as_str().unwrap();
    assert!(
        selector.contains("got an object with matched, index"),
        "{selector}"
    );
    assert_eq!(caught.result["thrown"], "page_exception");
    assert!(caught.result["closure"]
        .as_str()
        .unwrap()
        .contains("outer is not defined"));
    // A script that fakes success after an unknown outcome is still unknown.
    // The page promise never settles, so the 2 s budget runs out while it is pending.
    let faked = faked_unknown(&slot).await;
    assert!(
        matches!(faked, Err(ScriptFailure::OutcomeUnknown { .. })),
        "{faked:?}"
    );
    assert_eq!(
        site.count(),
        0,
        "the click after the unknown step must not be sent"
    );
    // Synchronous loop, then a never-settling promise with cancellation; the page still works.
    let looped = run(
        slot.clone(),
        "while (true) {}",
        json!({}),
        Duration::from_millis(500),
        Cancellation::new(),
    )
    .await;
    assert!(matches!(looped, Err(ScriptFailure::Failed { .. })));
    let cancel = Cancellation::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        stop.cancel();
    });
    let cancelled = run(
        slot.clone(),
        "await page.locator('#never').waitFor({timeout: 20000})",
        json!({}),
        Duration::from_secs(30),
        cancel,
    )
    .await;
    assert!(cancelled.unwrap_err().to_string().contains("cancelled"));
    assert_eq!(
        script(&slot, "return await page.title()", json!({}))
            .await
            .unwrap()
            .result,
        "表单测试"
    );
    // An action the script did not await: it either never ran, or the run is unknown.
    let unawaited = script(
        &slot,
        "page.click('#submit'); return 'returned early';",
        json!({}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    match unawaited {
        Ok(done) => {
            assert_eq!(done.result, "returned early");
            assert_eq!(site.count(), 0, "a success must not hide a sent click");
        }
        Err(ScriptFailure::OutcomeUnknown { .. }) => {}
        Err(other) => panic!("{other}"),
    }
    eprintln!("unawaited click: submissions = {}", site.count());
    close(slot).await;
}

async fn faked_unknown(
    slot: &PageSlot,
) -> Result<browser_use_rs::script::ScriptRun, ScriptFailure> {
    run(
        slot.clone(),
        r#"try { await page.evaluate(() => new Promise(() => {})); } catch (e) {}
        try { await page.click('#submit'); } catch (e) {}
        return {ok: true, errorCode: null};"#,
        json!({}),
        Duration::from_secs(2),
        Cancellation::new(),
    )
    .await
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_script_close_releases_only_this_page() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let pid = slot.lock().await.as_ref().unwrap().pid().unwrap();
    script(
        &slot,
        "await page.goto(browserUse.args.url)",
        json!({"url": site.url("/form")}),
    )
    .await
    .unwrap();
    let closed = script(
        &slot,
        "await browserUse.close({}); return 'closed'",
        json!({}),
    )
    .await
    .unwrap();
    assert!(closed.closed);
    assert!(slot.lock().await.is_none());
    #[cfg(unix)]
    // SAFETY: signal 0 only checks that the process exists.
    assert!(unsafe { libc::kill(pid as i32, 0) } != 0);
    let after = script(&slot, "await page.title()", json!({}))
        .await
        .unwrap_err();
    assert!(after.to_string().contains("no_page"));
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_goto_follows_a_page_that_moves_on_while_loading() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let args = json!({"hop": site.url("/hop"), "stuck": site.url("/stuck")});
    let moved = script(
        &slot,
        "await page.goto(browserUse.args.hop, {timeout: 8000}); return await page.url();",
        args.clone(),
    )
    .await
    .unwrap();
    assert_eq!(moved.result, site.url("/form"));
    // Sent, so it must not read as "nothing was dispatched".
    let stuck = script(
        &slot,
        "await page.goto(browserUse.args.stuck, {timeout: 1500});",
        args,
    )
    .await
    .unwrap_err();
    assert!(
        ["FAILED", "OUTCOME_UNKNOWN"].contains(&stuck.outcome()),
        "{stuck}"
    );
    let title = script(&slot, "return await page.title()", json!({}))
        .await
        .unwrap();
    assert_eq!(title.result, "stuck");
    close(slot).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a local Chrome"]
async fn live_select_option_takes_a_label_or_a_value() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let chosen = script(
        &slot,
        "await page.goto(browserUse.args.url);
         await page.evaluate(() => { document.body.innerHTML =
           '<select id=s><option value=0>none<option value=1> 2 <option value=2>1</select>'; });
         const s = page.locator('#s'), out = [];
         out.push(await page.selectOption('#s', {label: '2'}), await s.selectOption({value: '2'}), await s.selectOption('1'), await s.selectOption('none'));
         for (const bad of [{label: 'x'}, {label: '0'}, {index: 1}, {label: 'none', value: '0'}, {}, 3])
           try { await s.selectOption(bad, {timeout: 500}); out.push('chosen'); } catch (e) { out.push(e.message); }
         return out",
        json!({"url": site.url("/form")}),
    )
    .await
    .unwrap()
    .result;
    println!("{chosen:#}");
    // The second option shows "2" but its value is "1".
    assert_eq!(chosen[0], "1");
    assert_eq!(chosen[1], "2");
    assert_eq!(chosen[2], "1");
    assert_eq!(chosen[3], "0");
    for i in [4, 5] {
        assert!(chosen[i].as_str().unwrap().contains("no option with label"));
    }
    for i in 6..10 {
        assert!(chosen[i].as_str().unwrap().contains("{label}"), "{chosen}");
    }
}

/// Signing out loads another page while the wait is still looking at the old one.
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_wait_for_function_goes_on_after_a_navigation() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let done = script(
        &slot,
        "await page.goto(browserUse.args.child);
         await page.evaluate(url => { setTimeout(() => { location.href = url; }, 300); }, browserUse.args.form);
         const name = await page.waitForFunction(s => document.querySelector(s)?.id, '#submit');
         let error;
         try { await page.waitForFunction(() => false, undefined, {timeout: 300}); } catch (e) { error = [e.reason, e.message]; }
         let thrown;
         try { await page.waitForFunction(() => { throw new Error('boom'); }); } catch (e) { thrown = e.message; }
         return {name, error, thrown};",
        json!({"child": site.url("/child"), "form": site.url("/form")}),
    )
    .await
    .unwrap()
    .result;
    assert_eq!(done["name"], "submit", "{done}");
    assert_eq!(done["error"][0], "timeout", "{done}");
    assert!(done["error"][1].as_str().unwrap().contains("/form"), "{done}");
    assert!(done["thrown"].as_str().unwrap().contains("boom"), "{done}");
    close(slot).await;
}

/// A frame's document can be read through the frame, also from another site.
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_frame_evaluate_reads_the_frame_document() {
    let site = support::site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let other = site.url("/child").replace("127.0.0.1", "localhost");
    let done = script(
        &slot,
        "await page.goto(browserUse.args.url);
         await page.evaluate(src => new Promise(done => {
           const f = document.createElement('iframe'); f.name = 'other'; f.onload = done; f.src = src; document.body.append(f);
         }), browserUse.args.other);
         const read = (s) => [location.hostname, document.title, document.querySelector(s).textContent, performance.now() > 0];
         const out = [await page.frameLocator('#child').evaluate(read, '#go'), await page.frame({name: 'other'}).evaluate(read, '#go')];
         const all = await page.frames();
         out.push(await all[0].evaluate(() => document.title));
         out.push(await page.frameLocator('#child').evaluate(async () => (await Promise.resolve(7))));
         try { await page.frameLocator('#child').evaluate(() => { throw new Error('boom'); }); } catch (e) { out.push(e.message); }
         return out;",
        json!({"url": site.url("/more"), "other": other}),
    )
    .await
    .unwrap()
    .result;
    assert_eq!(done[0], json!(["127.0.0.1", "child", "go", true]), "{done}");
    assert_eq!(done[1], json!(["localhost", "child", "go", true]), "{done}");
    assert_eq!(done[2], "more", "{done}");
    assert_eq!(done[3], 7, "{done}");
    assert!(done[4].as_str().unwrap().contains("boom"), "{done}");
    close(slot).await;
}
