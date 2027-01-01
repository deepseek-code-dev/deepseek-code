//! Real Chrome on a Mac, through the installed Computer Use helper. Started by
//! `tests/fixtures/cua_macos.py`, which also serves the pages.
#![cfg(target_os = "macos")]
use deepseek_code_core::tools::cua_repl::execute_cua_js;
use serde_json::{json, Value};

async fn call(code: &str) -> Value {
    let input = json!({"code":code, "timeout_ms":60_000});
    execute_cua_js(input).await.unwrap()
}

async fn run(code: &str) -> Value {
    let out = call(code).await;
    assert_eq!(out["success"], true, "{code}: {out}");
    out["value"].clone()
}

async fn refused(code: &str, reason: &str) {
    let out = call(code).await;
    assert_eq!(out["is_error"], true, "{code}: {out}");
    assert!(out["error"].to_string().contains(reason), "{out}");
}

#[tokio::test]
#[ignore = "run via tests/fixtures/cua_macos.py on a Mac with the Computer Use helper"]
async fn chrome_windows_behind_others() {
    let base = std::env::var("CUA_TEST_URL").expect("started by cua_macos.py");
    let start = std::time::Instant::now();
    let steps = run(&format!(
        "var app = await cua.openBrowser({{profile:'fixture', url:'{base}/login'}});
         await app.getByLabel('Email').fill('ada@b.example');
         await app.getByRole('button', {{name:'Next step'}}).click();
         await app.waitForURL('/done');
         const page = await app.readPage();
         await app.getByRole('link', {{name:'Back'}}).click(); await app.waitForURL('/login');
         return [page, await app.getByRole('button', {{name:'Help'}}).count(), await app.getByRole('heading', {{name:'Sign in'}}).isVisible()]"
    ))
    .await;
    println!("one call: {steps} in {:?}", start.elapsed());
    assert!(steps[0].as_str().unwrap().contains("All finished"), "{steps}");
    assert_eq!(steps[1], 2);
    assert_eq!(steps[2], true);

    // The fixture opens a second window of the same profile on request. Each
    // window keeps its own page and neither needs the keyboard.
    let pair = run(&format!(
        "const first = app.windowId; await app.goto('{base}/second');
         let list; for (let i = 0; i < 100; i++) {{ list = (await app.listWindows()).windows; if (list.length > 1) break; await cua.sleep(100); }}
         var other = await cua.getApp(app.app, {{windowId: list.find(w => w.window_id !== first).window_id}});
         await other.goto('{base}/front'); await app.goto('{base}/login');
         await app.getByLabel('Email').fill('Side@b.example 中文');
         const again = await cua.openBrowser({{profile:'fixture'}});
         return [await app.getByLabel('Email').inputValue(), (await other.url()).endsWith('/front'), again.app === app.app, list.length]"
    ))
    .await;
    assert_eq!(pair, json!(["Side@b.example 中文", true, true, 2]));
    // Someone works in the other window of the same Chrome: it keeps the
    // keyboard while this one is filled, clicked and sent elsewhere.
    for step in [
        "await app.getByLabel('Email').fill('behind@b.example')",
        "await app.getByRole('button', {name:'Next step'}).click(); await app.waitForURL('/done')",
        &format!("await app.goto('{base}/login')"),
    ] {
        run(&format!("await other.activateWindow(); {step}; return 1")).await;
        refused("await app.pressKey('Enter')", "only while it is in front").await;
        run("await other.pressKey('Escape'); return 1").await;
        println!("kept the keyboard: {step}");
    }

    // Chrome drops these keys, so they must not be reported as sent.
    refused("await app.typeText('lost')", "only while it is in front").await;
    refused("await app.goto('file:///etc/hosts')", "http or https").await;
    let typed = run(
        "await app.activateWindow(); await app.getByLabel('Email').click(); await app.pressKey('Cmd+A'); await app.typeText('typed');
         await cua.sleep(400); return await app.getByLabel('Email').inputValue()",
    )
    .await;
    assert_eq!(typed, "typed");
    // A closed window is not replaced by another one.
    run("await other.activateWindow(); await other.pressKey('Cmd+W'); await cua.sleep(800); return 1").await;
    refused("await other.click([300, 300])", "is closed").await;
}
