//! Chrome extensions of persistent profiles against a real Chrome: loading
//! two unpacked extensions, their options and popup pages, settings that
//! survive a restart, profiles that keep their own extensions, turning one
//! off, removing one, and the Vault guard. Ignored by default; run with
//! `--ignored` as a non-root user with a display.

use browser_use_rs::script::{run, ScriptFailure};
use browser_use_rs::session::{self, NativeSession, Opener, Paths, ProfileChoice};
use browser_use_rs::LaunchOptions;
use deepseek_code_toolscript::Cancellation;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

async fn script(controller: &NativeSession, code: &str, args: Value) -> Result<Value, ScriptFailure> {
    run(controller.slot.clone(), code, args, Duration::from_secs(60), Cancellation::new())
        .await
        .map(|done| done.result)
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
}

async fn open(controller: &NativeSession, opener: &Opener, profile: &str) {
    controller
        .ensure_page_with(opener, Some(ProfileChoice::Named(profile.into())))
        .await
        .unwrap();
}

async fn close(controller: &NativeSession) {
    script(controller, "await browserUse.close({}); return 1", json!({})).await.unwrap();
}

fn id_named(list: &Value, name: &str) -> String {
    list["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name)
        .unwrap_or_else(|| panic!("{name} missing: {list}"))["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_extensions_per_profile_survive_restarts() {
    let site = browser_test_site::start();
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let paths = |s: &str| Paths::new(&state, &dir.path().join("shots"), s);
    let opener = Opener::Launch(LaunchOptions::discover().unwrap());
    // Copies the browser can read, as an extension folder a person keeps.
    let proxy_dir: PathBuf = dir.path().join("ext/proxy-settings");
    let notes_dir: PathBuf = dir.path().join("ext/notes");
    copy(&browser_test_site::extension_dir("proxy-settings"), &proxy_dir);
    copy(&browser_test_site::extension_dir("notes"), &notes_dir);
    let host = paths("host");
    session::change_profile_extensions(&host, "work", true, |s| {
        s.load = vec![proxy_dir.canonicalize()?, notes_dir.canonicalize()?];
        Ok(())
    })
    .unwrap();
    session::change_profile_extensions(&host, "home", true, |s| {
        s.load = vec![notes_dir.canonicalize()?];
        Ok(())
    })
    .unwrap();

    let a = session::open(&paths("A"), "A").unwrap();
    open(&a, &opener, "work").await;
    let list = script(&a, "return await browserUse.extensions()", json!({})).await.unwrap();
    assert_eq!(list["available"], true, "{list}");
    let proxy = id_named(&list, "Fixture Proxy Settings");
    let notes = id_named(&list, "Fixture Notes");
    assert_eq!(proxy, session::unpacked_extension_id(&proxy_dir).unwrap(), "the host computes the same ID");
    let page = list["extensions"].as_array().unwrap().iter().find(|e| e["id"] == proxy.as_str()).unwrap()["pages"].clone();
    assert_eq!(page, json!({"options": "options.html", "popup": "popup.html"}));
    // The options page: switch to the fixture server as an HTTP proxy.
    let port = site.url("/").trim_start_matches("http://127.0.0.1:").trim_end_matches('/').to_owned();
    let saved = script(
        &a,
        r#"await browserUse.openExtensionPage({id: browserUse.args.id, page: 'options'});
await page.getByText('loaded: direct').waitFor();
await page.selectOption('#mode', 'fixed');
await page.fill('#host', '127.0.0.1');
await page.fill('#port', browserUse.args.port);
await page.click('#save');
await page.getByText('saved: fixed').waitFor();
await browserUse.openExtensionPage({id: browserUse.args.notes});
await page.fill('#note', 'work note');
await page.click('#save');
await page.getByText('saved: work note').waitFor();
return 1"#,
        json!({"id": proxy, "port": port, "notes": notes}),
    )
    .await
    .unwrap();
    assert_eq!(saved, 1);
    let proxied = || site.count("proxied");
    let before = proxied();
    let title = script(&a, "await page.goto('http://proxied.test/list'); return await page.title()", json!({}))
        .await
        .unwrap();
    assert_eq!(title, "Orders");
    assert!(proxied() > before, "the page came through the extension's proxy");
    let popup = script(
        &a,
        "await browserUse.openExtensionPage({id: browserUse.args.id, page: 'popup'}); await page.getByText('proxy 127.0.0.1').waitFor(); return await page.textContent('#current')",
        json!({"id": proxy}),
    )
    .await
    .unwrap();
    assert_eq!(popup, json!(format!("proxy 127.0.0.1:{port}")));
    // Extensions that could read typed values keep Vault values away.
    {
        let slot = a.slot.lock().await;
        let untrusted = slot.as_ref().unwrap().untrusted_extensions().await.unwrap();
        assert_eq!(untrusted.len(), 2, "{untrusted:?}");
    }

    // Close and start again: both extensions and their settings are back.
    close(&a).await;
    open(&a, &opener, "work").await;
    let back = script(
        &a,
        r#"await browserUse.openExtensionPage({id: browserUse.args.id});
await page.getByText('loaded: fixed').waitFor();
const port = await page.inputValue('#port');
await browserUse.openExtensionPage({id: browserUse.args.notes});
await page.getByText('loaded: work note').waitFor();
await page.goto('http://proxied.test/list');
return {port, title: await page.title(), count: (await browserUse.extensions()).extensions.length}"#,
        json!({"id": proxy, "notes": notes}),
    )
    .await
    .unwrap();
    assert_eq!(back, json!({"port": port, "title": "Orders", "count": 2}));
    close(&a).await;

    // Another profile: only its own extension, with its own (empty) settings.
    let b = session::open(&paths("B"), "B").unwrap();
    open(&b, &opener, "home").await;
    let home = script(
        &b,
        r#"const list = await browserUse.extensions();
await browserUse.openExtensionPage({id: browserUse.args.notes});
await page.getByText('loaded:').waitFor();
return {names: list.extensions.map(e => e.name), note: await page.inputValue('#note')}"#,
        json!({"notes": notes}),
    )
    .await
    .unwrap();
    assert_eq!(home, json!({"names": ["Fixture Notes"], "note": ""}));
    close(&b).await;

    // A profile without extension settings runs none.
    open(&b, &opener, "plain").await;
    let plain = script(&b, "return await browserUse.extensions()", json!({})).await.unwrap();
    assert_eq!(plain["available"], false, "{plain}");
    let refused = script(&b, "await browserUse.openExtensionPage({id: 'Fixture Notes'})", json!({}))
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("extensions are off"), "{refused}");
    let direct = script(&b, "await page.goto(browserUse.args.url)", json!({"url": format!("chrome-extension://{notes}/settings.html")}))
        .await
        .unwrap_err();
    assert!(!direct.to_string().is_empty());
    close(&b).await;

    // Turned off, then removed: the person's settings apply at the next start.
    session::change_profile_extensions(&host, "work", false, |s| {
        s.disabled.push(notes.clone());
        Ok(())
    })
    .unwrap();
    open(&a, &opener, "work").await;
    let off = script(&a, "return (await browserUse.extensions()).extensions.map(e => [e.name, e.enabled])", json!({}))
        .await
        .unwrap();
    assert!(off.as_array().unwrap().contains(&json!(["Fixture Notes", false])), "{off}");
    {
        let slot = a.slot.lock().await;
        let untrusted = slot.as_ref().unwrap().untrusted_extensions().await.unwrap();
        assert_eq!(untrusted, vec!["Fixture Proxy Settings".to_owned()], "only enabled ones count");
    }
    close(&a).await;
    session::change_profile_extensions(&host, "work", false, |s| {
        s.load.retain(|d| !d.ends_with("notes"));
        s.disabled.clear();
        s.uninstall.push(notes.clone());
        s.vault_trusted.push(proxy.clone());
        Ok(())
    })
    .unwrap();
    open(&a, &opener, "work").await;
    let left = script(&a, "return (await browserUse.extensions()).extensions.map(e => e.name)", json!({}))
        .await
        .unwrap();
    assert_eq!(left, json!(["Fixture Proxy Settings"]));
    {
        let slot = a.slot.lock().await;
        assert!(slot.as_ref().unwrap().untrusted_extensions().await.unwrap().is_empty());
    }
    let setup = session::profile_extensions(&host, "work").unwrap().unwrap();
    assert!(setup.uninstall.is_empty(), "a removal is done once applied");
    close(&a).await;
}
