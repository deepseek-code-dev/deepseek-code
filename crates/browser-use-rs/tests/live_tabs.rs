//! Tabs, popups, page events and frame screenshots against a real Chrome.
//! Ignored by default; run with `--ignored` as a non-root user with a
//! display.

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

/// The RGB of a pixel near the left edge, half way down, of a PNG file.
/// (The checkout page dims and partly covers the frame with its modal.)
fn left_pixel(path: &str) -> (u8, u8, u8, u32, u32) {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let channels = info.color_type.samples();
    let (w, h) = (info.width, info.height);
    let at = ((h / 2 * w + 5) as usize) * channels;
    (buf[at], buf[at + 1], buf[at + 2], w, h)
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_tabs_oauth_popup_new_tab_and_closed_tab_recovery() {
    let site = browser_test_site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    script(&slot, "await page.goto(browserUse.args.url); return 1", json!({"url": site.url("/popup")}))
        .await
        .unwrap();
    // Another part of the same page: no new document loads.
    let base = site.url("/popup");
    let parts = script(
        &slot,
        "const out = []; for (const part of ['#a', '#b', '#b', '']) { await page.goto(browserUse.args.base + part); out.push(await page.evaluate(() => location.hash)); }
         await page.evaluate(() => { window.kept = 1; }); await page.goto(browserUse.args.base + '#c');
         const kept = await page.evaluate(() => window.kept); await page.goto(browserUse.args.base); return [out, kept]",
        json!({"base": base}),
    )
    .await
    .unwrap();
    assert_eq!(parts, json!([["#a", "#b", "#b", ""], 1]));
    // A sign-in popup: switch to it, allow, and it closes itself.
    let popup = script(
        &slot,
        "const p = page.waitForPopup(); await page.click('#connect'); await p; await page.click('#allow'); return 1",
        json!({}),
    )
    .await
    .unwrap();
    assert_eq!(popup, 1);
    // A read goes on in the remaining tab and says so.
    let done = script(
        &slot,
        "await page.getByText('connected: allowed').waitFor(); return await page.textContent('#link')",
        json!({}),
    )
    .await
    .unwrap();
    assert_eq!(done, "connected: allowed");
    let notes = slot.lock().await.as_mut().unwrap().take_notices();
    let notes = serde_json::to_string(&notes).unwrap();
    assert!(notes.contains("was closed"), "{notes}");

    // An action meant for a closed tab is not sent.
    script(&slot, "const p = page.waitForPopup(); await page.click('#tab'); await p; return 1", json!({}))
        .await
        .unwrap();
    script(&slot, "await page.evaluate(() => window.close()); return 1", json!({}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let refused = script(&slot, "await page.click('#connect'); return 1", json!({}))
        .await
        .unwrap_err();
    let refused = refused.to_string();
    assert!(refused.contains("tab_closed") && refused.contains("Nothing was done"), "{refused}");
    let url = script(&slot, "return page.url()", json!({})).await.unwrap();
    assert!(url.as_str().unwrap().ends_with("/popup"), "{url}");

    // A new tab of the task's own browser; the old one stays open.
    let tabs = script(
        &slot,
        "await browserUse.newTab(browserUse.args.url); const list = await browserUse.targets(); return {url: await page.url(), tabs: list.length}",
        json!({"url": site.url("/list")}),
    )
    .await
    .unwrap();
    assert!(tabs["url"].as_str().unwrap().ends_with("/list"), "{tabs}");
    assert!(tabs["tabs"].as_u64().unwrap() >= 2, "{tabs}");
    // page.on fails with a pointer to what works instead.
    let on = script(&slot, "page.on('console', () => {}); return 1", json!({}))
        .await
        .unwrap_err();
    assert!(on.to_string().contains("browserUse.events"), "{on}");
    close(slot).await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_tabs_events_and_frame_screenshots() {
    let site = browser_test_site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let mark = script(
        &slot,
        "await page.goto(browserUse.args.url); return (await browserUse.events({types: ['console']})).next",
        json!({"url": site.url("/list?token=abc123secret")}),
    )
    .await
    .unwrap();
    script(
        &slot,
        r#"await page.evaluate(async () => {
  console.log('hello', 42);
  setTimeout(() => { throw new Error('boom') }, 0);
  await fetch('/api/items');
  await fetch('http://127.0.0.1:9/none').catch(() => {});
  await new Promise(r => setTimeout(r, 300));
}); return 1"#,
        json!({}),
    )
    .await
    .unwrap();
    let events = script(&slot, "return await browserUse.events({since: browserUse.args.since})", json!({"since": mark}))
        .await
        .unwrap();
    let list = events["events"].as_array().unwrap();
    let kinds: Vec<&str> = list.iter().filter_map(|e| e["kind"].as_str()).collect();
    for kind in ["console", "pageerror", "request", "response", "requestfailed"] {
        assert!(kinds.contains(&kind), "{kind} missing: {events}");
    }
    assert!(list.iter().any(|e| e["kind"] == "console" && e["text"] == "hello 42"), "{events}");
    assert!(list.iter().any(|e| e["kind"] == "pageerror" && e["text"].as_str().unwrap().contains("boom")), "{events}");
    let text = events.to_string();
    assert!(!text.contains("abc123secret"), "{text}");
    // Only newer events after `next`, and a type filter.
    let later = script(
        &slot,
        "await page.evaluate(() => console.warn('later')); return await browserUse.events({since: browserUse.args.since, types: ['console']})",
        json!({"since": events["next"]}),
    )
    .await
    .unwrap();
    let later = later["events"].as_array().unwrap();
    assert_eq!(later.len(), 1, "{later:?}");
    assert_eq!(later[0]["level"], "warning");
    let bad = script(&slot, "return await browserUse.events({types: ['cookies']})", json!({}))
        .await
        .unwrap_err();
    assert!(bad.to_string().contains("events types"), "{bad}");

    // An element inside a cross-site frame is captured where it is.
    script(&slot, "await page.goto(browserUse.args.url); return 1", json!({"url": site.url("/checkout")}))
        .await
        .unwrap();
    let frames = script(&slot, "return await browserUse.frames()", json!({})).await.unwrap();
    assert!(frames.to_string().contains("own"), "the terms frame should run in its own process: {frames}");
    let shot = script(
        &slot,
        r#"const f = page.frameLocator('#terms');
await f.locator('#terms-state').evaluate(el => { el.style.background = 'rgb(255, 0, 0)'; el.style.height = '40px'; });
return await f.locator('#terms-state').screenshot()"#,
        json!({}),
    )
    .await
    .unwrap();
    let path = shot["path"].as_str().or(shot.as_str()).unwrap().to_owned();
    let (r, g, b, w, h) = left_pixel(&path);
    assert!(r > 200 && g < 60 && b < 60, "the frame screenshot shows {r},{g},{b} ({w}x{h}), not the red element");
    close(slot).await;
}
