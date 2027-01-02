//! Exercise the actual tool, not an installed CLI or a mock PlatformBackend.
#![cfg(target_os = "linux")]

use deepseek_code_core::tools::cua_repl::{definitions, execute_cua_js, execute_cua_js_reset};
use serde_json::{json, Value};
use std::env;

async fn call(display: Option<&str>, code: &str) -> Value {
    let mut input = json!({"code":code,"timeout_ms":30000});
    if let Some(display) = display {
        input["display"] = display.into();
    }
    execute_cua_js(input).await.unwrap()
}

async fn run(code: &str) -> Value {
    let result = call(None, code).await;
    assert_eq!(result["success"], true, "{code}: {result}");
    result["value"].clone()
}

async fn rejected(code: &str, reason: &str) {
    let result = call(None, code).await;
    assert_eq!(result["is_error"], true, "{code}: {result}");
    assert!(
        result["error"].as_str().unwrap().contains(reason),
        "{code}: {result}"
    );
    println!("refused {code}: {}", result["error"]);
}

#[tokio::test]
async fn display_is_sticky_local_and_replaces_the_vm_without_mutating_display() {
    let before = env::var_os("DISPLAY");
    assert_eq!(
        definitions()[0].input_schema["properties"]["display"]["type"],
        "string"
    );
    for bad in [
        json!(null),
        json!(77),
        json!("tcp/host:77"),
        json!(":77.1x"),
    ] {
        assert!(execute_cua_js(json!({"code":"return 1", "display":bad}))
            .await
            .is_err());
    }
    assert_eq!(
        call(Some(":77"), "var selected = 42; return selected;").await["value"],
        42
    );
    assert_eq!(run("return selected").await, 42);
    assert_eq!(call(Some(":77"), "return selected").await["value"], 42);
    assert_eq!(
        call(Some(":78"), "var next = 1; return typeof selected").await["value"],
        "undefined"
    );
    execute_cua_js_reset(json!({})).await.unwrap();
    assert_eq!(run("return typeof next").await, "undefined");
    assert_eq!(env::var_os("DISPLAY"), before);
}

const SECRET: &str = "Vault-Test_42!";

/// The host action behind `cua.fillFromVault()`, with a fixed value instead of a Vault.
async fn fill(pid: u32, window: &Value, exe: &str) -> Result<bool, String> {
    use deepseek_code_computer_use::platform::linux::{fill_secure_field, SecureTarget};
    let target: SecureTarget = serde_json::from_value(json!({
        "app":pid.to_string(), "pid":pid, "window_id":window, "exe":exe
    }))
    .unwrap();
    let result = fill_secure_field(target, || Some(SECRET.to_owned().into())).await;
    println!("fill {window} {exe}: {result:?}");
    result.map_err(|e| e.to_string())
}

async fn screenshot(code: &str, marker: &str) {
    let result = call(None, code).await;
    let snap = &result["value"];
    assert_eq!(snap["has_screenshot"], true, "{result}");
    assert_eq!(snap["window_title"], marker);
    if marker == "Other" {
        assert_eq!(snap["element_count"], 0);
        assert!(snap["notes"]
            .to_string()
            .contains("AT-SPI2 tree unavailable"));
    }
    let bytes = std::fs::read(result["screenshot_path"].as_str().unwrap()).unwrap();
    let (w, h) = deepseek_code_computer_use::contract::validate_png_dimensions(&bytes).unwrap();
    assert_eq!(snap["window_bounds"]["width"], w);
    assert_eq!(snap["window_bounds"]["height"], h);
    println!(
        "PNG {marker}: {} {}x{} {} bytes; notes {}",
        snap["window_id"],
        w,
        h,
        bytes.len(),
        snap["notes"]
    );
}

#[tokio::test]
#[ignore = "requires a disposable X11 session and private D-Bus; never use a live desktop"]
async fn isolated_linux_x11() {
    assert_eq!(env::var("CUA_ISOLATED").as_deref(), Ok("1"));
    assert!(env::var_os("DISPLAY").is_none());
    let display = env::var("CUA_TEST_DISPLAY").unwrap();
    assert!(display.strip_prefix(':').unwrap().parse::<u16>().unwrap() >= 200);
    let pid = env::var("CUA_PAIR").unwrap().parse::<u32>().unwrap();
    let other = env::var("CUA_OTHER").unwrap().parse::<u32>().unwrap();
    let noax = env::var("CUA_NOAX").unwrap().parse::<u32>().unwrap();
    let diag = run("return await cua.diagnostics()").await;
    assert_eq!(diag["ready"], false);
    println!("unset: {diag}");
    rejected("await cua.listApps()", "DISPLAY").await;
    let diag = call(Some(&display), "return await cua.diagnostics()").await;
    println!("selected: {diag}");
    assert_eq!(diag["value"]["display"], display);
    assert_eq!(diag["value"]["ready"], true);
    if env::var_os("CUA_MISSING_BUS").is_some() {
        assert_eq!(diag["value"]["atspi_bus"], false);
        screenshot(
            &format!("return await (await cua.getApp('{other}')).getState()"),
            "Other",
        )
        .await;
        return;
    }
    assert_eq!(diag["value"]["atspi_bus"], true);
    if env::var_os("AT_SPI_BUS_ADDRESS").is_some() {
        assert_eq!(diag["value"]["atspi_source"], "environment");
    }
    let apps = run("return (await cua.listApps()).apps").await;
    assert!(apps
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["pid"] == pid && a["name"] == "CuaFixture" && a["window_count"] == 2));
    let wins = run(&format!(
        "var pair = await cua.getApp('{pid}'); var wins = (await pair.listWindows()).windows; return wins"
    )).await;
    assert_eq!(wins.as_array().unwrap().len(), 2);
    println!("pair windows: {wins}");
    if env::var_os("CUA_X11_ONLY").is_some() {
        assert_eq!(diag["value"]["atspi_source"], "x11");
        let tree = run("return (await pair.getAXState({windowId:wins.find(w=>w.title==='Alpha').window_id})).rendered_tree").await;
        assert!(tree.as_str().unwrap().contains("Press-Alpha"));
        rejected("await pair.activateWindow()", "bound windowId").await;
        rejected(
            &format!("await (await cua.getApp('{other}',{{windowId:wins[0].window_id}})).activateWindow()"),
            "windowId",
        )
        .await;
        let activated = run("const titles = [];
             for (const title of ['Alpha','Beta']) {
               const win = wins.find(w => w.title === title);
               const bound = await cua.getApp(pair.app, {windowId:win.window_id});
               if (!(await bound.activateWindow()).delivered) throw Error('not delivered');
               titles.push((await bound.waitForAX(t => t.window_focused)).window_title);
             }
             return titles;")
        .await;
        assert_eq!(activated, json!(["Alpha", "Beta"]));
        return;
    }
    assert_eq!(
        run("return (await cua.listWindows('cua-instance')).windows.length").await,
        4
    );
    rejected(
        "await (await cua.getApp('CuaFixture')).getAXState()",
        "multiple",
    )
    .await;
    rejected("await pair.getAXState()", "multiple").await;
    rejected("await pair.getAXState({windowId:'lost'})", "windowId").await;
    rejected("await pair.getAXState({windowId:''})", "windowId").await;
    rejected(
        &format!("await (await cua.getApp('{other}',{{windowId:wins[0].window_id}})).getAXState()"),
        "windowId",
    )
    .await;
    let missing = run(&format!(
        "var missing = await cua.getApp('{noax}'); return await missing.getAXState()"
    ))
    .await;
    assert_eq!(missing["element_count"], 0);
    let diagnosis = call(None, "return await missing.diagnostics()").await;
    assert_eq!(diagnosis["value"]["status"], "target_not_registered");
    assert_eq!(diagnosis["value"]["ax_ready"], false);
    assert!(diagnosis.get("screenshot_path").is_none());
    let absent = call(
        None,
        "return await missing.findElementsDetailed('missing', {profile:true})",
    )
    .await;
    assert_eq!(absent["value"]["complete"], false);
    assert_eq!(absent["value"]["profile"]["screenshots"], 0);
    assert!(absent.get("screenshot_path").is_none());
    assert!(
        missing["notes"].to_string().contains("not registered"),
        "{missing}"
    );
    println!("missing AX: {}", missing["notes"]);
    assert_eq!(missing["has_screenshot"], true, "{missing}");
    assert!(missing["notes"].to_string().contains("clickScreenshot"));
    screenshot("return await missing.getAXState()", "NoAX").await;
    // The window is behind others and never had focus: no separate activation step.
    let clicked = run(
        "var s = (await missing.getAXState()).screenshot_size; return (await missing.clickScreenshot([60, s.height - 12])).delivered",
    )
    .await;
    assert_eq!(clicked, true);
    let python = std::fs::read_link(format!("/proc/{noax}/exe")).unwrap();
    let python = python.to_str().unwrap();
    let window = &missing["window_id"];
    let wrong = fill(noax, window, "/usr/bin/other").await.unwrap_err();
    assert!(wrong.contains("executable"), "{wrong}");
    assert!(!fill(noax, window, python).await.unwrap());
    // Click, type and press keys in one script, in a window without any controls.
    let script = "var h = s.height; await missing.clickScreenshot([60, h - 46]); await missing.pressKey('Ctrl+A'); \
        await missing.typeText('Typed 中文, Ok! 试试'); await missing.pressKey('Shift+Tab'); await missing.pressKey('Enter');";
    let typed = call(None, script).await;
    assert_eq!(typed["success"], true, "{typed}");
    assert!(typed.get("screenshot_path").is_none(), "{typed}");
    let report = typed["after_input"].as_str().unwrap();
    println!("after input: {report}");
    assert!(report.contains("changed") && report.contains("not attached"));
    let path = report.split("attached: ").nth(1).unwrap().split(". Read").next().unwrap();
    assert!(std::path::Path::new(path).exists(), "{path}");
    for (key, reason) in [("Super+L", "desktop"), ("Alt+Tab", "desktop"), ("Nope", "unknown key")] {
        rejected(&format!("await missing.pressKey('{key}')"), reason).await;
    }
    let mismatch = run(&format!(
        "return await (await cua.getApp('{other}')).getAXState()"
    ))
    .await;
    assert_eq!(mismatch["element_count"], 0);
    assert_eq!(mismatch["ax_status"], "window_not_matched");
    assert!(
        mismatch["notes"].to_string().contains("no unique"),
        "{mismatch}"
    );
    println!("mismatched AX: {}", mismatch["notes"]);

    let home = std::path::PathBuf::from(env::var_os("HOME").unwrap());
    let chrome = env::var("CUA_CHROME").unwrap_or_default();
    let chrome_edit = env::var("CUA_CHROME_EDIT").as_deref() == Ok("1");
    if !chrome.is_empty() {
        let pids: Vec<u32> = chrome.split(',').map(|p| p.parse().unwrap()).collect();
        assert_eq!(pids.len(), 2);
        let list = run("return (await cua.listWindows('Google Chrome')).windows").await;
        assert_eq!(list.as_array().unwrap().len(), 2);
        println!("Chrome windows: {list}");
        rejected(
            "await (await cua.getApp('Google Chrome')).getAXState()",
            "multiple",
        )
        .await;
        for (i, marker) in ["Red", "Blue"].iter().enumerate() {
            let started = std::time::Instant::now();
            let snap = run(&format!(
                "var chromePid = '{}'; var cw = (await cua.listWindows(chromePid)).windows[0];
                 var browser = await cua.getApp(chromePid,{{windowId:cw.window_id}});
                 return await browser.getAXState()",
                pids[i]
            ))
            .await;
            println!(
                "Chrome {marker}: PID {} id {} controls {} notes {} AX {:?}",
                snap["pid"],
                snap["window_id"],
                snap["element_count"],
                snap["notes"],
                started.elapsed()
            );
            assert_eq!(snap["pid"], pids[i]);
            let tree = snap["rendered_tree"].as_str().unwrap();
            assert!(
                tree.contains(&format!("Offline{marker}")),
                "missing Offline{marker}"
            );
            assert!(!tree.contains(if i == 0 { "OfflineBlue" } else { "OfflineRed" }));
            screenshot(
                "return await browser.getScreenshot()",
                "LocalFixture - Google Chrome",
            )
            .await;
        }
        let found = run("var hit = (await browser.findElements('OfflineBlue')).find(x=>x.role.includes('button')); return hit").await;
        println!("Chrome action target {found}");
        let expected = env::var("CUA_BLUE_ACTIONS").unwrap();
        let names: Vec<_> = expected.lines().collect();
        assert!(!names.is_empty());
        assert_eq!(found["actions"], json!(names));
        assert!(found["line"]
            .as_str()
            .unwrap()
            .contains(&format!("actions=[{}]", names.join(","))));
        rejected(
            "await browser.setValue(hit.index,'NotEditable')",
            "not editable",
        )
        .await;
        rejected(
            "await browser.performSecondaryAction(hit.index,'missingAction')",
            "no pointer fallback",
        )
        .await;
        let clicked = run("return await browser.click(hit.index)").await;
        println!("Chrome click: {clicked}");
        assert_eq!(clicked["delivered"], true);
        assert_eq!(
            clicked["summary"],
            format!("invoked AT-SPI2 action {}", names[0])
        );
        let after =
            run("await cua.sleep(250); return await browser.findElements('ClickedBlue')").await;
        assert!(!after.as_array().unwrap().is_empty());
        println!("Chrome readback: {after}");
        let field = run("var fields = (await browser.findElements('FixtureTextBlue')).filter(x=>x.editable && x.enabled); return fields").await;
        println!("Chrome text target: {field}");
        assert_eq!(field.as_array().unwrap().len(), 1);
        assert!(matches!(field[0]["role"].as_str(), Some("entry" | "text")));
        let write = "return await browser.setValue(fields[0].index,'BlueTest42')";
        if chrome_edit {
            let written = run(write).await;
            println!("Chrome setValue: {written}");
            assert_eq!(written["delivered"], true);
        } else {
            rejected(write, "lacks EditableText").await;
            rejected(
                "var pasteBox = (await browser.findElements('PasteBlue')).find(x=>x.editable); await browser.pasteText(pasteBox.index,'wrong focus')",
                "focus",
            ).await;
            // An AX activate action can focus a web node without activating its frame.
            run("var rect = (await browser.findElements('PasteBlue')).find(x=>x.editable).frame;
                await browser.click([rect.x + (rect.width >> 1), rect.y + (rect.height >> 1)]);
                var freshBox = (await browser.findElements('PasteBlue')).find(x=>x.editable);
                if (!freshBox.line.includes(' focused')) throw Error(freshBox.line);").await;
            for (command, ack) in [("hold", "held"), ("release", "released")] {
                std::fs::write(home.join(command), b"").unwrap();
                tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    while !home.join(ack).exists() {
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                })
                .await
                .unwrap();
                if command == "hold" {
                    rejected("await browser.pasteText(freshBox.index,'blocked')", "clipboard occupied").await;
                    rejected(
                        "var box = (await browser.findElements('InsertBlue')).find(x=>x.editable); await browser.insertText(box.index,'wrong focus')",
                        "focus",
                    ).await;
                    let inserted = run(r#"
                        var pos = box.frame;
                        await browser.click([pos.x + (pos.width >> 1), pos.y + (pos.height >> 1)]);
                        var editor = (await browser.getAXTree()).nodes.find(n=>n.name==='InsertBlue' && n.focused);
                        var result = await browser.insertText(editor.index,'中文🌏\nLine 2');
                        var changed = await browser.waitForAX(t=>t.nodes.some(n=>n.name==='InsertEvents:0:0:1:1'));
                        return [result.delivered,changed.nodes.find(n=>n.id===editor.id).text];
                    "#).await;
                    assert_eq!(inserted, json!([true, "中文🌏\nLine 2"]));
                    println!("Chrome one drop and input, no keys or paste: {inserted}");
                    rejected(
                        "var filled = (await browser.findElements('InsertBlue')).find(x=>x.editable); await browser.insertText(filled.index,'overwrite')",
                        "empty entry",
                    ).await;
                    run(r#"
                        var focusBox = async name => {
                            const a = (await browser.findElements(name)).find(x=>x.editable).frame;
                            await browser.click([a.x + (a.width >> 1), a.y + (a.height >> 1)]);
                            const t = await browser.waitForAX(s=>s.nodes.some(n=>n.name===name && n.focused));
                            return t.nodes.find(n=>n.name===name && n.focused).index;
                        };
                    "#).await;
                    rejected(
                        "await browser.insertText(await focusBox('CoveredBlue'),'blocked')",
                        "does not hit",
                    )
                    .await;
                    rejected(
                        "await browser.insertText(await focusBox('MismatchBlue'),'test')",
                        "readback mismatch",
                    )
                    .await;
                    let actual = run("return (await browser.getAXTree()).nodes.find(n=>n.name==='MismatchBlue').text").await;
                    assert_eq!(actual, "Changed:1");
                    run("await focusBox('PasteBlue')").await;
                }
            }
            let structure = run(r#"
                var initial = await browser.getAXTree({textLimit:'max'});
                var emptyBox = initial.nodes.find(n=>n.name==='PasteBlue' && n.editable);
                var link = initial.nodes.find(n=>n.name==='RouteBlue' && n.role==='link');
                var item = initial.nodes[link.parent];
                return [initial.window_focused, emptyBox.text, emptyBox.focused,
                    emptyBox.interfaces.includes('Text'), link.url, link.attributes.current,
                    item.role, item.attributes.posinset, initial.nodes[item.parent].attributes['xml-roles'],
                    initial.nodes.some(n=>n.is_password), JSON.stringify(initial).includes('HiddenBlue')];
            "#).await;
            println!("Chrome structured AX: {structure}");
            assert_eq!(
                structure,
                json!([
                    true,
                    "",
                    true,
                    true,
                    "https://example.org/messages/123",
                    "page",
                    "article",
                    "1",
                    "feed",
                    true,
                    false
                ])
            );
            // A pinned script sees the same desktop, but not the caller's globals.
            use sha2::{Digest, Sha256};
            let dir = home.join("data/skills/fixture/scripts");
            std::fs::create_dir_all(&dir).unwrap();
            let script = r#"
                const app = await cua.getApp(String(args.pid));
                const tree = await app.waitForAX(t => t.window_focused);
                return [typeof browser, args.literal, tree.nodes.some(n=>n.id===args.id)];
            "#;
            std::fs::write(dir.join("cua.js"), script).unwrap();
            let literal = "\")); throw 1; //\n${bad()}\\";
            let id = run("return emptyBox.id").await;
            let request = json!({
                "code":"cua.runSkill()", "display":display, "skill":"fixture",
                "sha256":format!("{:x}", Sha256::digest(script)),
                "args":{"pid":pids[1], "literal":literal, "id":id},
            });
            let result = execute_cua_js(request).await.unwrap();
            assert_eq!(
                result["value"],
                json!(["undefined", literal, true]),
                "{result}"
            );
            let paste = run("return await browser.pasteText(emptyBox.index,'测试\\nLine 2')").await;
            assert_eq!(paste["delivered"], true, "{paste}");
            let observed = run(r#"
                var finalTree = await browser.waitForAX(t=>t.nodes.some(n=>n.name==='PasteEvents:1:1'),
                    {timeoutMs:5000, textLimit:'max'});
                return finalTree.nodes.find(n=>n.id===emptyBox.id).text;
            "#).await;
            assert_eq!(observed, "测试\nLine 2");
            rejected(
                "await browser.waitForAX(()=>false,{timeoutMs:100})",
                "AX wait timed out",
            )
            .await;
            rejected(
                "await browser.getAXTree({maxTreeNodes:3})",
                "Incomplete structured AX tree",
            )
            .await;
            rejected(
                "await browser.pasteText(emptyBox.index,'blocked')",
                "no active snapshot",
            )
            .await;
            let events = run("return await browser.findElements('PasteEvents:1:1')").await;
            assert!(!events.as_array().unwrap().is_empty(), "{events}");
            println!("Chrome one paste, one input: {paste}");
            rejected(
                "var draft = (await browser.findElements('PasteBlue')).find(x=>x.editable); await browser.pasteText(draft.index,'overwrite')",
                "empty entry",
            ).await;
        }
    }
    std::fs::write(home.join("present"), b"").unwrap();
    let focused = run("await cua.sleep(350); return (await pair.listWindows()).windows.filter(w=>w.focused).map(w=>w.title)").await;
    assert_eq!(focused, json!(["Beta"]));
    let alpha = run("var alpha = await cua.getApp(pair.app,{windowId:wins.find(w=>w.title==='Alpha').window_id}); return await alpha.getAXState()").await;
    let beta = run("var beta = await cua.getApp(pair.app,{windowId:wins.find(w=>w.title==='Beta').window_id}); return await beta.getAXState()").await;
    for (snap, yes, no) in [
        (&alpha, "Press-Alpha", "Press-Beta"),
        (&beta, "Press-Beta", "Press-Alpha"),
    ] {
        assert_eq!(snap["pid"], pid);
        assert!(
            snap["rendered_tree"].as_str().unwrap().contains(yes),
            "{snap}"
        );
        assert!(!snap["rendered_tree"].as_str().unwrap().contains(no));
        assert!(!snap["notes"].to_string().contains("diffed"));
        println!("AX {yes}: {}", snap["rendered_tree"]);
    }
    let results = call(
        None,
        "return await beta.findMany(['Press-Beta','FixtureTextBeta','absent'],{profile:true})",
    )
    .await;
    assert_eq!(results["tool_calls"], 1, "{results}");
    let batch = &results["value"];
    assert_eq!(batch["complete"], true);
    assert_eq!(batch["results"][0]["matches"].as_array().unwrap().len(), 1);
    assert_eq!(batch["results"][2]["matches"], json!([]));
    assert_eq!(batch["profile"]["screenshots"], 0);
    let partial = run("return await beta.findElementsDetailed('absent',{maxTreeNodes:1})").await;
    assert_eq!(partial["status"], "truncated");
    assert_eq!(partial["scanned"], 1);
    let frames = run("const samples=[]; for(let i=0;i<4;i++){const s=await beta.getScreenshot({profile:true}); if (!s.has_screenshot) throw Error(s.notes); samples.push(s.profile.total_ms)} return samples").await;
    println!("GTK cold and warm screenshot ms: {frames}");
    let combined =
        run("return await beta.getAXStateAndScreenshot({settle:true,changeMs:0,profile:true})")
            .await;
    assert_eq!(combined["has_screenshot"], true);
    assert_eq!(combined["settled"], true);
    assert_eq!(combined["ax_status"], "ok");
    screenshot("return await beta.getScreenshot()", "Beta").await;
    let filler = run("return (await beta.findElements('filler')).find(x=>x.role==='filler')").await;
    assert_eq!(filler["actions"], json!([]));
    println!("GTK no Action: {filler}");
    rejected("await alpha.click(0)", "not ").await;
    rejected("await pair.click(0)", "windowId").await;
    assert_eq!(
        run("return (await alpha.click([30,30])).delivered").await,
        true
    );
    let focused =
        run("return (await pair.listWindows()).windows.filter(w=>w.focused).map(w=>w.title)").await;
    assert_eq!(focused, json!(["Alpha"]));
    // A recognizable visible text field never receives the value.
    let from_bottom = |y: u32| {
        format!("return (await beta.click([60,(await pair.listWindows()).windows.find(w=>w.title==='Beta').bounds.height-{y}])).delivered")
    };
    assert_eq!(run(&from_bottom(46)).await, true);
    let visible = fill(pid, &beta["window_id"], python).await.unwrap_err();
    assert!(visible.contains("not a password field"), "{visible}");
    assert_eq!(run(&from_bottom(12)).await, true);
    run("return (await alpha.click([2,2])).delivered").await;
    assert!(fill(pid, &beta["window_id"], python).await.unwrap());
    rejected("await beta.click([-1,30])", "outside").await;
    if !chrome_edit {
        let field = run("var entries = (await beta.findElements('FixtureTextBeta')).filter(x=>x.enabled && x.editable); return entries").await;
        println!("GTK text target: {field}");
        assert_eq!(field.as_array().unwrap().len(), 1);
        assert_eq!(field[0]["role"], "text");
        let written = run("return await beta.setValue(entries[0].index,'')").await;
        println!("GTK clear with setValue: {written}");
        assert_eq!(written["delivered"], true);
        assert_eq!(run(&from_bottom(46)).await, true);
        let written = run("var empty = (await beta.findElements('FixtureTextBeta')).find(x=>x.editable); return await beta.insertText(empty.index,'BlueTest42中文🌏')").await;
        println!("GTK insertText: {written}");
        assert_eq!(written["delivered"], true);
    }
    let clicked = run("return await beta.clickAndWait({target:{name:'Press-Beta',role:'push button'},expect:{name:'Confirmed-Beta',role:'push button'},timeoutMs:2000})").await;
    assert_eq!(clicked, json!({"delivered":true,"verified":true}));
    let after = run("return await beta.findElements('Confirmed-Beta')").await;
    assert_eq!(after.as_array().unwrap().len(), 1);
    println!("GTK readback: {after}");
    screenshot("return await beta.getScreenshot()", "Beta").await;
    std::fs::write(home.join("remap"), b"").unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !home.join("remapped").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    screenshot(
        "await beta.waitForAX(t=>t.window_focused); return await beta.getScreenshot()",
        "Beta",
    )
    .await;
    std::fs::write(home.join("resize"), b"").unwrap();
    screenshot(
        "await beta.waitForAX(t=>t.window_bounds.width===420); return await beta.getScreenshot()",
        "Beta",
    )
    .await;
    std::fs::write(home.join("overlay"), b"").unwrap();
    run("await cua.sleep(200)").await;
    assert!(home.join("covered").exists());
    rejected("await beta.click([40,40])", "covered").await;
    rejected("await beta.scroll('down',{x:40,y:40})", "covered").await;
    rejected("await beta.drag(40,40,42,42)", "covered").await;
    for _ in 0..2 {
        screenshot("return await beta.getScreenshot()", "Beta").await;
    }
    let second = env::var("CUA_SECOND").unwrap();
    assert!(second.strip_prefix(':').unwrap().parse::<u16>().unwrap() >= 200);
    let switched = call(Some(&second), "var secondScreen = 1; return [typeof beta, (await cua.listWindows('CuaFixture')).windows.map(w=>w.title)]").await;
    println!("second display {second}: {switched}");
    assert_eq!(switched["value"], json!(["undefined", ["Second"]]));
    rejected(
        &format!(
            "await (await cua.getApp('CuaFixture',{{windowId:'{}'}})).getScreenshot()",
            beta["window_id"].as_str().unwrap()
        ),
        "windowId",
    )
    .await;
    let wrong = call(
        Some(&format!("{display}.99")),
        "return [typeof secondScreen,await cua.diagnostics()]",
    )
    .await;
    println!("invalid screen: {wrong}");
    assert_eq!(wrong["value"][0], "undefined");
    assert_eq!(wrong["value"][1]["ready"], false);
    rejected("await cua.listApps()", "X11 connect failed").await;
    let rebound = call(
        Some(&display),
        &format!(
            "var rebound = await cua.getApp('{pid}',{{windowId:'{}'}}); return typeof beta",
            beta["window_id"].as_str().unwrap()
        ),
    )
    .await;
    assert_eq!(rebound["value"], "undefined");
    rejected("await rebound.click(0)", "no active snapshot").await;
    let fresh = run("return await rebound.getAXState()").await;
    assert!(!fresh["notes"].to_string().contains("diffed"));
    assert!(fresh["rendered_tree"]
        .as_str()
        .unwrap()
        .contains("Confirmed-Beta"));
    execute_cua_js_reset(json!({})).await.unwrap();
    assert_eq!(run("return (await cua.diagnostics()).ready").await, false);
    assert!(env::var_os("DISPLAY").is_none());
}

/// Run through tests/fixtures/cua_browser.py, which starts everything privately.
#[tokio::test]
#[ignore = "requires a disposable X11 session, a window manager and Chrome"]
async fn chrome_locators() {
    assert_eq!(env::var("CUA_ISOLATED").as_deref(), Ok("1"));
    let base = env::var("CUA_TEST_URL").unwrap();
    let start = std::time::Instant::now();
    let steps = run(&format!(
        r#"
        var app = await cua.openBrowser({{profile:'fixture', url:'{base}/login'}});
        await app.getByLabel('Email').fill('a@b.example');
        await app.getByRole('button', {{name:'next'}}).click();
        await app.waitForURL('/done');
        await app.getByText('All finished').waitFor();
        return [await app.getByRole('link').textContent(), await app.getByRole('button').count()];
        "#
    ))
    .await;
    println!("one call: {steps} in {:?}", start.elapsed());
    assert_eq!(steps, json!(["Back", 0]));
    let again = run(&format!(
        "const pid = app.app; app = await cua.openBrowser({{profile:'fixture'}}); await app.goto('{base}/login');
         return [pid === app.app, await app.getByLabel('Email').inputValue()]"
    ))
    .await;
    assert_eq!(again, json!([true, "old text"]));
    rejected("await app.getByRole('button',{name:'Help'}).click({timeoutMs:400})", "2 matches").await;
    rejected("await app.getByRole('button',{name:'Next step'}).click({timeoutMs:400})", "disabled").await;
    rejected("await app.getByRole('button',{name:'Nope'}).click({timeoutMs:400})", "Next step").await;
    rejected("await app.getByLabel('Password').fill('x',{timeoutMs:400})", "field Password").await;
    rejected("await app.getByRole('password').fill('x')", "never types passwords").await;
    let found = run(&format!(
        "const [email, password] = (await app.findMany(['Email','Password'])).results.map(r => r.matches.find(m => /entry|password/.test(m.role)));
         return [email.name, email.value, password.value ?? null, (await app.url()) === '{base}/login']"
    ))
    .await;
    assert_eq!(found, json!(["Email", "old text", null, true]));
    let read = run(&format!(
        "const page = await app.readPage(); await app.goto('{base}/login'); await app.getByLabel('Email').fill('x@b.example');
         await app.getByRole('button', {{name:'next'}}).click(); return [page, await app.readPage()]"
    ))
    .await;
    println!("{read:#}");
    let (page, next) = (read[0].as_str().unwrap(), read[1].as_str().unwrap());
    assert!(page.contains("# Sign in") && page.contains("entry \"Email\" = \"old text\""), "{page}");
    assert!(!page.contains("HiddenFixture") && page.contains("\"Next step\" (disabled)"), "{page}");
    assert!(next.contains("Working") || next.contains("All finished"), "{next}");
    // Two windows of one profile: the covered one is filled, sent and navigated
    // while the other keeps the focus.
    let side = run(&format!(
        "await app.goto('{base}/login'); await app.pressKey('Ctrl+N');
         let list; for (let i = 0; i < 60; i++) {{ list = (await app.listWindows()).windows; if (list.length > 1 && list.some(w => w.focused && w.window_id !== app.windowId)) break; await cua.sleep(50); }}
         const top = list.find(w => w.window_id !== app.windowId);
         var other = await cua.getApp(app.app, {{windowId: top.window_id}}); await other.goto('{base}/front');
         const active = async () => (await app.listWindows()).windows.find(w => w.focused)?.window_id === top.window_id;
         const before = await active();
         await app.getByLabel('Email').fill('Side@b.example 中文');
         const typed = [await app.getByLabel('Email').inputValue(), await active()];
         await app.goto('{base}/done?side'); await app.goto('{base}/login');
         const after = [await app.getByLabel('Email').inputValue(), await active(), (await other.url()).endsWith('/front')];
         await other.pressKey('Ctrl+W');
         return [before, ...typed, ...after]"
    ))
    .await;
    assert_eq!(
        side,
        json!([true, "Side@b.example 中文", true, "old text", true, true])
    );
    // An editor made of blocks that is taller than the window takes several
    // lines as a drop, and a short text as keys.
    for text in ["Hello Anna,\n\nplease send it on Friday.\nThank you", "Thank you"] {
        let reply = run(&format!(
            "await app.goto('{base}/done'); await app.goto('{base}/reply');
             const body = app.getByLabel('Message body'); await body.fill({text:?}); return await body.inputValue()"
        ))
        .await;
        let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(words(reply.as_str().unwrap()), words(text));
    }
    // A two-step sign-in from the Vault; the page moves each field as it is filled.
    let win = run(&format!("await app.goto('{base}/vault'); await app.getByLabel('Account').click(); return app.windowId")).await;
    use deepseek_code_computer_use::platform::linux::{SecureFill, SecureTarget};
    use deepseek_code_core::tools::cua_repl::next_step::fill_and_report;
    let pid: u32 = win.as_str().unwrap().split('/').nth(1).unwrap().parse().unwrap();
    let target: SecureTarget = serde_json::from_value(json!({"app":pid.to_string(), "pid":pid, "window_id":win,
        "exe":std::fs::read_link(format!("/proc/{pid}/exe")).unwrap()})).unwrap();
    let put = |visible, text: &str| {
        let (target, text) = (target.clone(), text.to_owned());
        async move { fill_and_report(target, visible, true, || Some(text.clone().into())).await }
    };
    assert!(put(false, SECRET).await.unwrap_err().to_string().contains("not a password field"));
    let (done, next) = put(true, "user@b.example").await.unwrap();
    assert_eq!(done, SecureFill::EnterSent);
    // The next step comes with the fill: the password field, not the account.
    let next = next.unwrap();
    assert!(next.contains("now shows") && next.ends_with("Field: password text"), "{next}");
    assert!(!next.contains("user@b") && !next.contains("Account"), "{next}");
    run("await app.getByRole('password').click(); return 1").await;
    assert!(put(true, SECRET).await.unwrap_err().to_string().contains("ordinary text field"));
    let (done, next) = put(false, SECRET).await.unwrap();
    assert_eq!(done, SecureFill::EnterSent);
    let next = next.unwrap();
    assert!(next.contains("have not changed") && !next.contains(SECRET), "{next}");
    run("await app.getByText('Signed in').waitFor(); return 1").await;
    run("await app.pressKey('Ctrl+L'); return 1").await;
    assert!(put(true, "user@b.example").await.unwrap_err().to_string().contains("address bar"));
    // An error page names its state in the accessible title only.
    let left = run(&format!(
        "await app.pressKey('Ctrl+L'); await app.typeText('file:///~123/'); await app.pressKey('Delete'); await app.pressKey('Enter');
         await app.getByText(/file:\\/\\/\\/~123|ERR_/).waitFor({{scope:'window', timeoutMs:8000}}).catch(() => 0);
         await app.goto('{base}/done'); return await app.url()"
    ))
    .await;
    assert_eq!(left, json!(format!("{base}/done")));
    // A new tab has no web address, which is an answer and not a wait.
    let tab = run(&format!(
        "await app.pressKey('Ctrl+T'); await cua.sleep(500); const at = Date.now(), bare = await app.url(), took = Date.now() - at;
         await app.goto('{base}/done'); const there = await app.url(); await app.pressKey('Ctrl+W'); return [bare, took < 5000, there]"
    ))
    .await;
    assert_eq!(tab, json!(["", true, format!("{base}/done")]));
    // The user's own Chrome, twice: one window, which is not theirs.
    let own = run(&format!(
        "const a = await cua.openBrowser({{profile:'system', url:'{base}/login'}}); const b = await cua.openBrowser({{profile:'system'}});
         return [a.windowId === b.windowId, a.app !== app.app, (await b.readPage()).includes('# Sign in')]"
    ))
    .await;
    assert_eq!(own, json!([true, true, true]));
    // A window that opens while text is typed takes the focus, not the text.
    let path = "x".repeat(600);
    let kept = run(&format!(
        "await app.goto('{base}/steal'); await app.goto('{base}/login'); await app.getByLabel('Email').fill('{path}');
         const over = (await cua.listApps()).apps.find(a => /xterm/i.test(a.name));
         return [(await app.getByLabel('Email').inputValue()).length, (await cua.listWindows(String(over.pid))).windows[0].focused]"
    ))
    .await;
    assert_eq!(kept, json!([600, true]));
    let moved = run(&format!(
        "await app.goto('{base}/steal'); await app.goto('{base}/done?{path}');
         return [await app.url(), (await cua.listApps()).apps.some(a => /xterm/i.test(a.name))]"
    ))
    .await;
    assert_eq!(moved, json!([format!("{base}/done"), true]));
    let tree = run("return JSON.stringify(await app.getAXTree())").await;
    assert!(!tree.as_str().unwrap().contains("HiddenFixture"));
    // Another holder of the profile, such as the Browser tool, is told who has it.
    let profiles = browser_use_rs::session::shared_profiles_dir().unwrap();
    let err = browser_use_rs::session::lock_profile(&profiles, "fixture").unwrap_err();
    assert!(err.to_string().contains("PROFILE_BUSY"), "{err}");
}
