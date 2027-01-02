//! Snapshots, @refs, open shadow roots, frames() and ambiguous locators,
//! as scripts see them, against a real Chrome. Ignored by default; run with
//! `--ignored` as a non-root user with a display.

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

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_snapshot_shadow_dom_and_closed_roots() {
    let site = browser_test_site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let out = script(
        &slot,
        r#"await page.goto(browserUse.args.url);
await page.getByLabel('Coupon code').fill('SAVE');
await page.getByRole('button', { name: 'Apply' }).click();
const applied = await page.textContent('#out');
await page.locator('#deep').click();
const deep = await page.textContent('#out');
const inFrame = await page.frameLocator('#sframe').locator('#inframe').count();
const snap = await browserUse.snapshot();
return { applied, deep, inFrame, snap };"#,
        json!({"url": site.url("/shadow")}),
    )
    .await
    .unwrap();
    assert_eq!(out["applied"], "applied SAVE");
    assert_eq!(out["deep"], "deep clicked");
    assert_eq!(out["inFrame"], 1);
    let snap = out["snap"].as_str().unwrap();
    assert!(snap.contains("button \"Deep action\""), "{snap}");
    assert!(snap.contains("textbox \"Coupon code\" = \"SAVE\""), "{snap}");
    assert!(snap.contains("frame \"Shadow frame\":"), "{snap}");
    assert!(snap.contains("button \"In frame\""), "{snap}");
    assert!(snap.contains("closed shadow root"), "{snap}");
    assert!(!snap.contains("Hidden inside"), "{snap}");
    close(slot).await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_snapshot_refs_dialogs_frames_and_ambiguity() {
    let site = browser_test_site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    // The purchase dialog is open: only its contents can be used.
    let first = script(
        &slot,
        "await page.goto(browserUse.args.url); return await browserUse.snapshot();",
        json!({"url": site.url("/checkout")}),
    )
    .await
    .unwrap();
    let first = first.as_str().unwrap();
    assert!(first.contains("A dialog \"Confirm purchase\" is open"), "{first}");
    assert!(first.contains("textbox \"Price\" = \"$99.00\" [readonly, not-actionable]"), "{first}");
    assert!(first.contains("textbox \"Coupon\" = \"WINTER\" [disabled, not-actionable]"), "{first}");
    assert!(first.contains("combobox \"Seats\" = \"2\""), "{first}");
    assert!(first.contains("checkbox \"Auto-renew\" [unchecked]"), "{first}");
    assert!(first.contains("text \"Total: $198.00\""), "{first}");
    assert!(!first.contains("Billing"), "items behind the dialog are not listed: {first}");
    assert!(!first.contains("FIXTURESECRET"), "{first}");

    // Closed: everything, with refs; the API key stays hidden.
    let second = script(
        &slot,
        r#"await page.click('#cancel');
const snap = await browserUse.snapshot();
const ref = (pattern) => (snap.split('\n').find((l) => pattern.test(l)) || '').trim().split(' ')[0];
const agree = ref(/checkbox "I agree to the terms"/);
const billing = ref(/button "Continue" \(in Billing\)/);
await page.check(agree);
const terms = await page.frameLocator('#terms').locator('#terms-state').textContent();
await page.click(billing);
const note = await page.textContent('#note');
let ambiguous = '';
try { await page.click('button.continue'); } catch (e) { ambiguous = String(e.message); }
const frames = await browserUse.frames();
return { snap, agree, billing, terms, note, ambiguous, frames, again: await browserUse.snapshot() };"#,
        json!({}),
    )
    .await
    .unwrap();
    let snap = second["snap"].as_str().unwrap();
    assert!(snap.contains("textbox \"Your API key\" = [hidden] [readonly, not-actionable]"), "{snap}");
    assert!(!snap.contains("FIXTURESECRET"), "{snap}");
    assert!(snap.contains("button \"Continue\" (in Billing)"), "{snap}");
    assert!(snap.contains("button \"Continue\" (in Shipping)"), "{snap}");
    assert!(snap.contains("frame \"Terms\" (other site):"), "{snap}");
    assert!(snap.contains("text \"Tax: $9.90\""), "{snap}");
    assert!(second["agree"].as_str().unwrap().starts_with('@'), "{second}");
    assert_eq!(second["terms"], "agreed");
    assert_eq!(second["note"], "billing");
    let ambiguous = second["ambiguous"].as_str().unwrap();
    assert!(ambiguous.contains("AMBIGUOUS"), "{ambiguous}");
    assert!(ambiguous.contains("in Billing") && ambiguous.contains("in Shipping"), "{ambiguous}");
    // The same element keeps its reference.
    let again = second["again"].as_str().unwrap();
    let agree = second["agree"].as_str().unwrap();
    assert!(again.contains(&format!("{agree} checkbox \"I agree to the terms\" [checked]")), "{again}");
    let frames = second["frames"].as_array().unwrap();
    assert!(frames.iter().any(|f| f["process"] == "own" && f["title"] == "Terms"), "{frames:?}");
    assert_eq!(site.count("order"), 0);
    close(slot).await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_snapshot_stale_refs_and_frame_lookup() {
    let site = browser_test_site::start();
    let dir = tempfile::tempdir().unwrap();
    let slot = slot(dir.path()).await;
    let out = script(
        &slot,
        r#"await page.goto(browserUse.args.spa);
let snap = await browserUse.snapshot();
const find = (s, pattern) => (s.split('\n').find((l) => pattern.test(l)) || '').trim().split(' ')[0];
const refresh = find(snap, /button "Refresh"/);
await page.click(refresh);
let stale = '';
try { await page.click(refresh); } catch (e) { stale = String(e.message); }
snap = await browserUse.snapshot();
const fresh = find(snap, /button "Refresh"/);
await page.click(fresh);
await page.goto(browserUse.args.nested);
await page.locator('#dyn').waitFor();
const dyn = await page.frame({ url: /frame-b\?v=1/ }).locator('#v').textContent();
const all = await page.frames();
const nested = all.find((f) => f.url().includes('v=nested'));
await nested.locator('#b-input').fill('via frames()');
await nested.locator('#b-go').click();
const out = await nested.locator('#b-out').textContent();
const large = await (async () => { await page.goto(browserUse.args.large); return browserUse.snapshot(); })();
return { refresh, stale, fresh, dyn, cross: nested.isCrossSite(), count: all.length, out, large };"#,
        json!({"spa": site.url("/spa"), "nested": site.url("/nested"), "large": site.url("/large")}),
    )
    .await
    .unwrap();
    let stale = out["stale"].as_str().unwrap();
    assert!(stale.contains("STALE_REF"), "{out}");
    assert_ne!(out["refresh"], out["fresh"]);
    assert_eq!(out["dyn"], "1");
    assert_eq!(out["cross"], true);
    assert!(out["count"].as_u64().unwrap() >= 4, "{out}");
    assert_eq!(out["out"], "B got via frames()");
    let large = out["large"].as_str().unwrap();
    assert!(large.contains("Showing 80 of"), "{large}");
    assert!(large.len() < 8000, "{} bytes", large.len());
    close(slot).await;
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_file_inputs_and_wait_for_function() {
    let site = browser_test_site::start();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("orders.xlsx");
    std::fs::write(&file, "x").unwrap();
    let slot = slot(dir.path()).await;
    let out = script(
        &slot,
        r#"await page.goto(browserUse.args.url);
await page.evaluate(() => { document.body.innerHTML = `
  <dialog id=open><label>Choose workbook<input id=f type=file hidden></label><button id=save disabled>Import</button></dialog>
  <dialog><input type=file aria-label="Closed dialog"></dialog><input type=file aria-label="Behind">`;
  document.querySelector('#open').showModal();
  document.querySelector('#f').onchange = () => setTimeout(() => { document.querySelector('#save').disabled = false; }, 400); });
const snap = await browserUse.snapshot();
const ref = snap.split('\n').find((l) => l.includes('file input')).trim().split(' ')[0];
await page.setInputFiles(ref, browserUse.args.file);
const early = await page.evaluate(() => document.querySelector('#save').disabled);
const ready = await page.waitForFunction((id) => !document.querySelector(id).disabled && 'ready', '#save');
let late = '';
try { await page.waitForFunction(() => false, null, { timeout: 200 }); } catch (e) { late = e.message; }
await page.evaluate(() => { document.title = 'Shop'; document.querySelector('#open').insertAdjacentHTML('afterbegin', '<h2>Pick a  file</h2><h2 hidden>Secret</h2>');
  document.body.insertAdjacentHTML('afterbegin', '<h1>Orders</h1>'); });
let none = '';
try { await page.waitForAny([{ text: 'Pick the file' }], { timeout: 300 }); } catch (e) { none = e.message; }
return { snap, early, ready, late, none, after: await browserUse.snapshot() };"#,
        json!({"url": site.url("/files"), "file": file}),
    )
    .await
    .unwrap();
    let snap = out["snap"].as_str().unwrap();
    assert!(snap.contains("file input \"Choose workbook\" = \"\" [use setInputFiles]"), "{snap}");
    assert!(!snap.contains("Closed dialog") && !snap.contains("Behind"), "{snap}");
    assert_eq!((&out["early"], &out["ready"]), (&json!(true), &json!("ready")), "{out}");
    assert!(out["late"].as_str().unwrap().contains("still false after 200 ms. The page now: "), "{out}");
    let none = out["none"].as_str().unwrap();
    assert!(none.contains("The page now: \"Shop\" http://127.0.0.1"), "{none}");
    assert!(none.ends_with(", showing \"Pick a file\", \"Orders\""), "{none}");
    assert!(out["after"].as_str().unwrap().contains("= \"orders.xlsx\""), "{out}");
    close(slot).await;
}
