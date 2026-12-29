use super::*;
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<Value>>>;

fn encrypted_fixture(args: &Value) -> Value {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use ring::{aead, agreement, rand::SystemRandom};
    use sha2::{Digest, Sha256};

    let public = STANDARD
        .decode(args["publicKey"].as_str().unwrap())
        .unwrap();
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, public);
    let private =
        agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new())
            .unwrap();
    let public = private.compute_public_key().unwrap();
    let key = agreement::agree_ephemeral(private, &peer, |shared| {
        aead::UnboundKey::new(&aead::AES_256_GCM, &Sha256::digest(shared)).unwrap()
    })
    .unwrap();
    let mut data = b"issued-fixture".to_vec();
    aead::LessSafeKey::new(key)
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key([0; 12]),
            aead::Aad::empty(),
            &mut data,
        )
        .unwrap();
    if args["selector"] == "#tampered" {
        data[0] ^= 1;
    }
    json!({"key":STANDARD.encode(public),"nonce":STANDARD.encode([0;12]),"data":STANDARD.encode(data)})
}

pub(crate) async fn mock() -> (Backend, Calls) {
    async fn tasks(State(calls): State<Calls>) -> Json<Value> {
        let mut tasks = vec![json!({"id":72}), json!({"id":"9007199254740993"})];
        for call in calls.lock().unwrap().iter() {
            if call["method"] == "start" && call["id"] != "13" {
                tasks.push(json!({"id":call["id"],"profile":call["params"]["profile"]}));
            }
        }
        Json(json!({"ok":true,"data":{"tasks":tasks}}))
    }
    async fn command(State(calls): State<Calls>, Json(body): Json<Value>) -> Json<Value> {
        calls.lock().unwrap().push(body.clone());
        if body["method"] == "start" {
            return Json(json!({"ok":body["id"] != "13", "msg":"DISPLAY_UNAVAILABLE"}));
        }
        assert_eq!(body["method"], "run_script");
        let data = match body["params"]["code"].as_str().unwrap() {
            ORIGIN_CHECK if body["id"] == "76" => {
                return Json(json!({"ok":false,"msg":"Target page, context or browser has been closed\nprivate"}));
            }
            ORIGIN_CHECK => {
                let first = calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|call| call["params"]["code"] == ORIGIN_CHECK)
                    .count()
                    == 1;
                if body["id"] == "73" && first {
                    return Json(json!({"ok":false,"msg":"private","data":{"actionStatus":"unknown"}}));
                }
                json!({"result":"https://example.test","logs":["private"],"state":"private"})
            }
            "null response" => return Json(Value::Null),
            "await page.screenshot()" | "await page.screenshot(); throw Error()" => {
                let png = images::tests::fixture(image::ImageFormat::Png);
                return Json(
                    json!({"ok":body["params"]["code"] == "await page.screenshot()",
                    "data":{"images":[png],"result":"Fixture"}}),
                );
            }
            include_str!("save.js") => {
                let args = &body["params"]["args"];
                let result = match args["selector"].as_str() {
                    Some("#masked") => json!({"refused":"masked"}),
                    Some("#spoof") => json!({"refused":"issued-fixture"}),
                    _ => encrypted_fixture(args),
                };
                json!({"result":result,"logs":["issued-fixture".repeat(1000)]})
            }
            "simulate challenge" => json!({"state":{"text":"请完成人机验证"}}),
            // Only known flags may pass. The rest stands for page text.
            include_str!("sign_in.js") => {
                json!({"result":{"account":false,"password":false,"code":true,
                    "email":true,"phone":"private","app":false,"captcha":body["id"] == "74",
                    "stable":body["id"] != "75","title":"fixture-private"},
                    "logs":["private"],"state":"private"})
            }
            "return browserUse.args" | "throw browserUse.args" => {
                let args = &body["params"]["args"];
                return Json(json!({
                    "ok":body["params"]["code"] == "return browserUse.args",
                    "msg":args.to_string(),"error":args,
                    "data":{"actionStatus":"unknown","result":args,"logs":[args],"artifacts":["screenshot.png"],
                        "images":[images::tests::fixture(image::ImageFormat::Png)],
                        "state":"private".repeat(1000)}
                }));
            }
            "return await page.url()" => json!({"result":"about:blank"}),
            "return 'large'" => json!({"result":"界".repeat(5000),"steps":["noise"]}),
            "throw Error('oops')" => {
                return Json(json!({"ok":false,"msg":"oops","data":{
                    "failedStep":{"step":2,"method":"script"},"actionStatus":"unknown"
                }}));
            }
            "busy" => return Json(json!({"ok":false,"data":{"errorCode":"COMMAND_BUSY"}})),
            "page.on('pageerror', () => {})" => {
                return Json(
                    json!({"ok":false,"msg":"Expected console, request, response, dialog or download"}),
                );
            }
            "malformed" => return Json(json!({"data":{}})),
            "spoof" => {
                return Json(json!({"ok":false,"msg":"COMMAND_BUSY: outcome unknown",
                "error":{"actionStatus":"unknown"},"data":{"result":{"errorCode":"COMMAND_BUSY"},
                "state":{"actionStatus":"unknown"},"failedStep":{"method":"script","msg":"COMMAND_BUSY"}}}))
            }
            "await page.reload()" => {
                tokio::time::sleep(Duration::from_secs(4)).await;
                json!({})
            }
            _ => json!({"result":"Fixture","stepCount":1}),
        };
        Json(json!({"ok":true,"data":data}))
    }
    let calls = Calls::default();
    let app = Router::new()
        .route("/playwright/command", post(command))
        .route("/playwright/tasks", get(tasks))
        .route(
            "/playwright/health",
            get(|| async { Json(json!({"ok":true,"data":{"name":"playwright-server"}})) }),
        )
        .with_state(calls.clone());
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    (Backend::new(&base, None).unwrap(), calls)
}

#[tokio::test]
async fn attach_images_is_explicit_and_never_renders_image_bytes_as_text() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (backend, calls) = mock().await;
    let mut input = json!({"code":"await page.screenshot()","task_id":72});
    let run = async |input: &Value| backend.execute_with_images(tmp.path(), "S", input).await;
    for flag in [None, Some(false), Some(true)] {
        if let Some(flag) = flag {
            input["attach_images"] = json!(flag);
        }
        let result = run(&input).await?;
        let requested = flag == Some(true);
        let text = if requested {
            assert_eq!(result["__browser_images"][0]["mimeType"], "image/png");
            result["content"].as_str().unwrap()
        } else {
            result.as_str().unwrap()
        };
        assert!(text.contains("result: Fixture") && !text.contains("iVBOR"));
        let params = calls.lock().unwrap().last().unwrap()["params"].clone();
        assert_eq!(params["attachImages"] == true, requested);
        assert_eq!(params["temporaryScreenshots"] == true, requested);
    }
    input["sensitive"] = json!(true);
    let result = run(&input).await?;
    assert!(!result.as_str().unwrap().contains("iVBOR"));
    let params = calls.lock().unwrap().last().unwrap()["params"].clone();
    assert!(params.get("attachImages").is_none());
    assert!(params.get("temporaryScreenshots").is_none());
    input["sensitive"] = json!(false);
    input["code"] = json!("await page.screenshot(); throw Error()");
    let failure = run(&input).await.unwrap_err().to_string();
    assert!(failure.contains("FAILED") && !failure.contains("iVBOR"));
    input["attach_images"] = json!("true");
    assert!(run(&input)
        .await
        .unwrap_err()
        .to_string()
        .contains("Expected boolean attach_images"));
    assert_eq!(calls.lock().unwrap().len(), 5);
    Ok(())
}

#[tokio::test]
async fn only_task_discovery_retries_a_transient_server_error() -> Result<()> {
    use axum::http::StatusCode;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let reads = Arc::new(AtomicUsize::new(0));
    let writes = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/playwright/tasks",
            get({
                let reads = reads.clone();
                move || async move {
                    match reads.fetch_add(1, Ordering::SeqCst) {
                        1 => Ok(Json(json!({"ok":true,"data":{"tasks":[{"id":72}]}}))),
                        4 => Err(StatusCode::FORBIDDEN),
                        5 => Ok(Json(json!({"ok":true,"data":{"tasks":[],"launching":{}}}))),
                        _ => Err(StatusCode::INTERNAL_SERVER_ERROR),
                    }
                }
            }),
        )
        .route(
            "/playwright/command",
            post({
                let writes = writes.clone();
                move || async move {
                    writes.fetch_add(1, Ordering::SeqCst);
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            }),
        );
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let backend = Backend::new(&format!("http://{}", socket.local_addr()?), None)?;
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });

    assert!(backend.task_active(72).await?);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert_eq!(
        classify_failure(&backend.task_active(72).await.unwrap_err()),
        None
    );
    assert_eq!(reads.load(Ordering::SeqCst), 4);
    assert!(backend.task_active(72).await.is_err());
    assert_eq!(reads.load(Ordering::SeqCst), 5);
    let busy = backend.task_active(72).await.unwrap_err();
    assert_eq!(classify_failure(&busy), Some(BrowserFailure::Busy));
    assert!(busy.to_string().contains("no script sent"));
    let err = backend
        .command(72, "run_script", json!({}), Duration::from_secs(2))
        .await
        .unwrap_err();
    assert_eq!(classify_failure(&err), Some(BrowserFailure::OutcomeUnknown));
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn withheld_failures_name_the_step_but_never_a_value() {
    let code = "const p = page;\nif (new URL(p.url()).origin !== 'x') return;\nawait p.locator('#otp').press('Enter');";
    let missing = withheld_failure(
        &json!({"data":{"cause":{"type":"ReferenceError","missing":"URL"},"failedStep":{"method":"script"}}}),
        code,
    );
    assert!(missing.starts_with("Failed: URL is not defined in scripts\n"), "{missing}");
    let property = withheld_failure(&json!({"data":{"cause":{"type":"TypeError","property":"origin"}}}), code);
    assert!(property.starts_with("Failed: the value before .origin is undefined or null\n"), "{property}");
    let press = withheld_failure(
        &json!({"data":{"cause":{"type":"Error","line":3},"failedStep":{"method":"locator.press","reason":"not_found"}}}),
        code,
    );
    assert!(press.starts_with("Failed: line 3, in press(), no matching element"), "{press}");
    let hostile = withheld_failure(
        &json!({"msg":"hunter2","data":{"cause":{"type":"hunter2","line":948271,"missing":"hunter2","property":"hunter2"},
            "frame":"hunter2","errorCode":"hunter2","failedStep":{"method":"page.hunter2","reason":"hunter2"}}}),
        code,
    );
    assert!(hostile.starts_with("The message is withheld"), "{hostile}");
    assert!(!hostile.contains("hunter2") && !hostile.contains("948271"), "{hostile}");
}

#[tokio::test]
async fn vault_only_expands_script_args_and_withholds_echoes_and_artifacts() -> Result<()> {
    use deepseek_code_vault::{Entry, Fields, Vault, Zeroizing};

    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let vault = Vault::open(root)?;
    vault.initialize(Some("fixture passphrase"))?;
    let secret = "fixture-\"secret\\value";
    let values = Fields::from([("token".into(), Zeroizing::new(secret.to_owned()))]);
    for (name, enabled) in [("login", true), ("disabled", false)] {
        vault.save(
            &Entry {
                name: name.into(),
                fields: vec!["token".into()],
                enabled,
                ..Entry::default()
            },
            &values,
        )?;
    }
    let mut input = json!({"code":"return browserUse.args","task_id":72,
        "args":{"nested":[false, 3, {"header":"Bearer vault://login/token"}]},
        "state":true,"attach_images":true,"description":"Check login"});
    assert!(b.execute(root, "V", &input).await.is_err());
    let target = crate::tools::vault::scope(Some(vault), async {
        for bad in [
            json!({"code":"return 'vault://login/token'"}),
            json!({"code":"return 1","args":{"a":["vault://login/token",{"vault://login/token":1}]}}),
            json!({"code":"return 1","task_id":72,"args":{"a":["vault://login/token","vault://missing/token"]}}),
            json!({"code":"return 1","task_id":72,"args":{"a":"vault://disabled/token"}}),
        ] {
            let err = b.execute(root, "V", &bad).await.unwrap_err();
            assert!(!format!("{err:#}").contains("fixture-"));
        }
        assert!(calls.lock().unwrap().is_empty());
        let success = b.execute(root, "V", &input).await?;
        input["code"] = json!("throw browserUse.args");
        input["sensitive"] = json!(false);
        let failure = b.execute(root, "V", &input).await.unwrap_err();
        let target = unknown_target(&failure).unwrap().clone();
        assert_eq!(classify_failure(&failure), Some(BrowserFailure::OutcomeUnknown));
        assert!(success.starts_with(&format!("run_script OK\n{}\nThe result is withheld", bound(72))), "{success}");
        let failure = format!("{failure:#}");
        assert!(failure.contains("The message is withheld"), "{failure}");
        assert!(!failure.contains("Page now:"));
        assert!(success.contains("\nPage now: it asks for a verification code (the page mentions email)."), "{success}");
        for text in [&success, &failure] {
            assert!(!text.contains("fixture-") && !text.contains("private") && !text.contains("screenshot"), "{text}");
        }
        Ok::<_, anyhow::Error>(target)
    })
    .await?;
    assert_eq!(b.check_origin(root, "another", &target).await, OriginCheck::Failed);
    let mut wrong_task = target.clone();
    wrong_task.id = 73;
    assert_eq!(b.check_origin(root, "V", &wrong_task).await, OriginCheck::Failed);
    assert_eq!(b.check_origin(root, "V", &target).await, OriginCheck::Checked);
    assert_eq!(
        input["args"]["nested"][2]["header"],
        "Bearer vault://login/token"
    );
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[1]["params"]["code"], include_str!("sign_in.js"));
    assert_eq!(calls[3]["params"]["code"], ORIGIN_CHECK);
    assert_eq!(calls[3]["params"]["args"], json!({}));
    for look in calls.iter().skip(1).step_by(2) {
        assert!(!look.to_string().contains("fixture-"));
    }
    for call in calls.iter().step_by(2) {
        assert_eq!(call["method"], "run_script");
        assert_eq!(call["params"]["sensitive"], true);
        assert!(call["params"].get("attachImages").is_none());
        assert!(call["params"].get("temporaryScreenshots").is_none());
        assert!(call["params"].get("description").is_none());
        assert_eq!(call["params"]["state"], false);
        assert_eq!(
            call["params"]["args"],
            json!({"nested":[false,3,{"header":format!("Bearer {secret}")}]})
        );
    }
    let dir = crate::data_layout::DataLayout::from_root(root).cache_dir("tool-outputs");
    assert!(!dir.exists());
    Ok(())
}

#[test]
fn the_sign_in_state_is_a_fixed_sentence() {
    let say = |flags: Value| sign_in_state(&json!({"ok":true,"data":{"result":flags}}));
    let one = |key: &str| {
        let mut flags = json!({"account":false,"password":false});
        flags[key] = json!(true);
        say(flags).unwrap()
    };
    assert_eq!(one("password"), "Page now: a password field is shown.");
    assert_eq!(one("none"), "Page now: no sign-in field is left; confirm the signed-in account.");
    assert!(one("rejected").contains("not accepted"));
    assert!(one("captcha").contains("CAPTCHA"));
    assert_eq!(say(json!("private")), None);
    assert_eq!(say(json!({"password":"private"})), None);
    assert_eq!(sign_in_state(&json!({"ok":false,"data":{"result":{"password":true}}})), None);
}

#[tokio::test]
async fn vault_save_requires_bound_page_and_authenticated_ciphertext() -> Result<()> {
    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let vault = deepseek_code_vault::Vault::open(root)?;
    vault.initialize(Some("fixture passphrase"))?;
    let mut input = json!({"code":"browserUse.saveToVault()", "args":{
        "name":"demo", "field":"token", "origin":"https://example.org", "selector":"#new"}});
    assert!(b.execute(root, "V", &input).await.is_err());
    let mixed = json!({"code":"await page.reload(); browserUse.saveToVault()"});
    let err = b.execute(root, "V", &mixed).await.unwrap_err();
    assert!(err.to_string().contains("must be the whole script"));
    crate::tools::vault::scope(Some(vault.clone()), async {
        assert!(b.execute(root, "V", &input).await.is_err());
        binding::bind(root, "V", &b, Some(72))?;
        let remote = Backend::new("https://example.org", None)?;
        assert!(remote.execute(root, "V", &input).await.is_err());
        for key in ["state", "task_id"] {
            let mut bad = input.clone();
            bad[key] = json!(true);
            assert!(b.execute(root, "V", &bad).await.is_err());
        }
        for (key, value) in [("selector", "vault://demo/password"), ("extra", "ignored")] {
            let mut bad = input.clone();
            bad["args"][key] = json!(value);
            assert!(b.execute(root, "V", &bad).await.is_err());
        }
        for origin in ["https://example.org/", "http://example.org", "https://x@y"] {
            let mut bad = input.clone();
            bad["args"]["origin"] = json!(origin);
            assert!(b.execute(root, "V", &bad).await.is_err());
        }
        assert!(calls.lock().unwrap().is_empty());
        input["args"]["selector"] = json!("#tampered");
        let err = b.execute(root, "V", &input).await.unwrap_err();
        assert!(!format!("{err:#}").contains("issued-fixture"));
        assert!(vault.list()?.is_empty());
        for (selector, reason) in [
            ("#masked", "value is masked"),
            ("#spoof", "Vault save failed"),
        ] {
            input["args"]["selector"] = json!(selector);
            let error = format!("{:#}", b.execute(root, "V", &input).await.unwrap_err());
            assert!(error.contains(reason), "{error}");
            assert!(!error.contains("issued-fixture"));
        }
        input["args"]["selector"] = json!("#new");
        let saved = b.execute(root, "V", &input).await?;
        assert_eq!(saved, format!("Saved vault://demo/token\n{}", bound(72)));
        assert!(b.execute(root, "V", &input).await.is_err());
        let access = crate::tools::vault::current().unwrap();
        assert!(access.expand("vault://demo/token")? == "issued-fixture");
        Ok::<_, anyhow::Error>(())
    })
    .await?;
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    for call in calls.iter() {
        assert_eq!(call["params"]["sensitive"], true);
        assert_eq!(call["params"]["state"], false);
        assert!(call["params"]["args"].get("name").is_none());
    }
    let dir = crate::data_layout::DataLayout::from_root(root).cache_dir("tool-outputs");
    assert!(!dir.exists());
    Ok(())
}

#[tokio::test]
async fn description_is_display_only_and_legacy_sensitive_is_still_accepted() -> Result<()> {
    let schema = definition().input_schema;
    assert_eq!(schema["properties"]["description"]["type"], "string");
    assert!(schema["properties"].get("sensitive").is_none());
    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let input = json!({"code":"return await page.url()", "task_id":72,
        "description":"Check current page", "sensitive":true});
    b.execute(tmp.path(), "A", &input).await?;
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0]["params"].get("description").is_none());
    assert_eq!(calls[0]["params"]["sensitive"], true);
    Ok(())
}

#[ignore = "the dsb backend: removed in Task 9"]
#[tokio::test]
async fn first_script_starts_once_then_reuses_the_saved_task() -> Result<()> {
    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    assert!(binding_hint(root, "A", Some(&b)).contains("unbound"));
    assert!(calls.lock().unwrap().is_empty());
    let code = "await page.goto(browserUse.args.url);\nreturn await page.title()";
    let input = json!({"code":code,"args":{"url":"about:blank"},"state":true,"timeout_ms":7000});
    let result = b.execute(root, "A", &input).await?;
    assert!(result.contains("result: Fixture"));
    let reopened = Backend::new(&b.base, None)?;
    reopened.execute(root, "A", &input).await?;
    b.execute(root, "B", &input).await?;
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 5);
    let id = calls[0]["id"].as_str().unwrap();
    assert!(result.contains(&binding_hint(root, "A", Some(&b))));
    assert!(binding_hint(root, "A", Some(&b)).contains(&format!("bound (task_id={id})")));
    assert_eq!(calls[0]["method"], "start");
    assert_eq!(calls[0]["params"]["headless"], false);
    assert_eq!(
        calls[1],
        json!({"id":id,"method":"run_script","responseMode":"compact",
        "params":{"code":code,"args":{"url":"about:blank"},"state":true,"timeoutMs":7000,"sensitive":false}})
    );
    assert_eq!(calls[1], calls[2]);
    assert_ne!(calls[3]["id"], id);
    Ok(())
}

#[tokio::test]
async fn named_profile_starts_once_reuses_and_never_closes_another_profile() -> Result<()> {
    let (backend, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let run = async |input: &Value| backend.execute(tmp.path(), "session", input).await;
    let named = json!({"code":"return 1", "profile":"work"});
    run(&named).await?;
    run(&named).await?;
    for other in [
        json!({"code":"return 1","profile":"home"}),
        json!({"code":"return 1","profile":" "}),
        json!({"code":"browserUse.start({})","profile":"work"}),
        json!({"code":"return 1","profile":"work","ensure_page":false}),
    ] {
        assert!(run(&other).await.is_err());
    }
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0]["params"]["profile"], "work");
    assert!(calls[1..].iter().all(|call| call["method"] == "run_script"));
    Ok(())
}

#[test]
fn a_profile_is_known_by_its_name_or_its_folder() {
    use super::http::active_profile;
    for (task, name) in [
        (json!({"profile":"work"}), Some("work")),
        (json!({"profileDir":"/home/u/.config/browseruse/profiles/named/work"}), Some("work")),
        (json!({"profileDir":"C:\\profiles\\named\\work"}), Some("work")),
        (json!({"profile":"home", "profileDir":"/p/named/work"}), Some("home")),
        (json!({"profileDir":"/home/u/.config/browseruse/profiles/shared"}), None),
        (json!({"id":72}), None),
    ] {
        assert_eq!(active_profile(&task), name, "{task}");
    }
}

#[tokio::test]
async fn a_script_that_starts_its_task_finds_none_open() -> Result<()> {
    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let code = "await browserUse.start({profile: 'work'});\nreturn 1";
    b.execute(tmp.path(), "A", &json!({"code":code})).await?;
    let sent = |calls: &Vec<Value>| calls.iter().map(|c| c["method"].clone()).collect::<Vec<_>>();
    assert_eq!(sent(&calls.lock().unwrap()), ["run_script"]);
    // Only a real call counts, and the caller may still ask for a page.
    b.execute(tmp.path(), "B", &json!({"code":"return browserUse.startHelp"})).await?;
    b.execute(tmp.path(), "C", &json!({"code":code,"ensure_page":true})).await?;
    assert_eq!(
        sent(&calls.lock().unwrap())[1..],
        ["start", "run_script", "start", "run_script"]
    );
    Ok(())
}

#[ignore = "the dsb backend: removed in Task 9"]
#[tokio::test]
async fn ownership_stale_binding_and_failed_start() -> Result<()> {
    let (mut b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let input = json!({"code":"return await page.title()"});
    b.execute(
        root,
        "A",
        &json!({"code":"return 1","task_id":"9007199254740993"}),
    )
    .await?;
    b.host_task = Some(123);
    assert!(binding_hint(root, "H", Some(&b)).contains("task_id=123"));
    assert!(b.execute(root, "A", &input).await.is_err());
    b.execute(root, "H", &input).await?;
    calls.lock().unwrap().clear(); // Simulate a backend restart.
    b.execute(root, "H", &input).await?;
    b.host_task = Some(13);
    let err = b.execute(root, "F", &input).await.unwrap_err();
    assert_eq!(classify_failure(&err), None);
    assert!(err.to_string().contains("script not sent"));
    assert!(err.to_string().contains("Task binding: bound (task_id=13)"));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0]["id"], "123");
    assert_eq!(calls[0]["method"], "start");
    assert_eq!(calls[1]["method"], "run_script");
    assert_eq!(calls[2]["method"], "start");
    Ok(())
}

#[tokio::test]
async fn discovery_and_invalid_input_do_not_start_a_task() -> Result<()> {
    let (mut b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let tool = definition();
    for hint in [
        "browserUse.targets",
        "browserUse.attach",
        "ensure_page:false",
        "targetId",
    ] {
        assert!(tool.description.contains(hint), "{hint}");
    }
    let schema = tool.input_schema;
    assert_eq!(schema["required"], json!(["code"]));
    assert!(schema["properties"].get("method").is_none());
    assert!(schema["properties"].get("steps").is_none());
    assert!(b.reachable().await);
    b.host_task = Some(123);
    for input in [
        json!({"method":"start"}),
        json!({"code":"return 1", "steps":[]}),
        json!({"code":" "}),
        json!({"code":"x".repeat((1 << 20) + 1)}),
        json!({"code":"return 1", "args":[]}),
        json!({"code":"return 1", "task_id":456}),
        json!({"code":"return 1", "timeout_ms":900001}),
        json!({"code":"return 1", "state":"yes"}),
    ] {
        assert!(b.execute(tmp.path(), "H", &input).await.is_err());
    }
    assert!(calls.lock().unwrap().is_empty());
    assert!(binding::saved(tmp.path(), "H", &b, None)?.is_none());
    Ok(())
}

#[test]
fn only_local_http_may_auto_start() -> Result<()> {
    let config = json!({"host":"config-host","port":10055});
    assert_eq!(
        http::endpoint(None, None, &config)?,
        "http://config-host:10055"
    );
    let v6 = http::endpoint(Some("::1".into()), Some("10050".into()), &config)?;
    for base in ["http://localhost:10049", "http://127.0.0.1:1234", &v6] {
        assert!(http::local_start_allowed(base, ""));
        for flag in ["False", "off", "0", "no"] {
            assert!(!http::local_start_allowed(base, flag));
        }
    }
    for base in [
        "https://localhost",
        "http://127.0.0.1:0",
        "http://localhost/proxy",
        "http://127.bad.test",
        "http://example.org",
    ] {
        assert!(!http::local_start_allowed(base, "1"));
    }
    Ok(())
}

#[tokio::test]
async fn timeout_and_script_errors_do_not_replay() -> Result<()> {
    let (mut b, calls) = mock().await;
    b.timeout = Duration::from_millis(250);
    let tmp = tempfile::tempdir()?;
    for (code, reason) in [
        ("await page.reload()", "outcome unknown"),
        ("throw Error('oops')", "failedStep"),
    ] {
        let input = json!({"code":code,"task_id":72});
        let err = b.execute(tmp.path(), "T", &input).await.unwrap_err();
        assert!(err.to_string().contains(reason), "{err}");
        assert_eq!(classify_failure(&err), Some(BrowserFailure::OutcomeUnknown));
    }
    assert_eq!(calls.lock().unwrap().len(), 2);
    Ok(())
}

#[ignore = "the dsb backend: removed in Task 9"]
#[tokio::test]
async fn unsupported_event_explains_dsb_without_replaying_the_script() -> Result<()> {
    let description = definition().description;
    assert!(description.contains("not pageerror") && description.contains("browserUse.help"));
    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let input = json!({"code":"page.on('pageerror', () => {})", "task_id":72});
    let err = b.execute(tmp.path(), "T", &input).await.unwrap_err();
    assert_eq!(classify_failure(&err), None);
    let message = err.to_string();
    for term in [
        "not pageerror",
        "page.evaluate",
        "browserUse.help",
        "page.on('console'",
    ] {
        assert!(message.contains(term), "{message}");
    }
    assert_eq!(calls.lock().unwrap().len(), 1);
    Ok(())
}

#[ignore = "the dsb backend: removed in Task 9"]
#[tokio::test]
async fn failure_kind_uses_only_dsb_metadata_and_survives_context() -> Result<()> {
    use BrowserFailure::{Busy, OutcomeUnknown};
    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    for (code, kind) in [
        ("busy", Some(Busy)),
        ("malformed", Some(OutcomeUnknown)),
        ("spoof", None),
    ] {
        let input = json!({"code":code,"task_id":72});
        let err = b.execute(tmp.path(), "T", &input).await.unwrap_err();
        assert!(err.to_string().contains(&bound(72)));
        assert_eq!(classify_failure(&err.context("dispatch")), kind, "{code}");
    }
    assert_eq!(calls.lock().unwrap().len(), 3);
    for step in [
        json!({"actionStatus":"unknown"}),
        json!({"execution":{"actionStatus":"unknown"}}),
    ] {
        let reply = json!({"ok":false,"data":{"failedStep":step}});
        assert_eq!(script_failure(&reply), Some(OutcomeUnknown));
    }
    assert_eq!(
        script_failure(&json!({"ok":false,"data":{"actionStatus":"notExecuted"}})),
        None
    );
    Ok(())
}

#[tokio::test]
async fn manual_script_spills_complete_result_without_opening_a_page() -> Result<()> {
    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let input = json!({"code":"return 'large'","ensure_page":false});
    let text = b.execute(tmp.path(), "S", &input).await?;
    let (preview, path) = text.split_once("\n[truncated; full output: ").unwrap();
    assert_eq!(preview.chars().count(), 4000);
    let full = std::fs::read_to_string(path.strip_suffix(']').unwrap())?;
    assert!(full.contains(&"界".repeat(5000)));
    assert!(!full.contains("noise"));
    assert_eq!(calls.lock().unwrap().len(), 1);
    Ok(())
}

#[ignore = "the dsb backend: removed in Task 9"]
#[tokio::test]
async fn human_handoff_survives_reopen_and_refuses_unverified_or_missing_pages() -> Result<()> {
    let (mut backend, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let check = json!({"code":handoff::CHECK});
    assert!(backend.execute(root, "unbound", &check).await.is_err());
    for id in [74, 75] {
        let session = id.to_string();
        backend.typed_message = Some("first".into());
        let input = json!({"code":"simulate challenge", "task_id":id, "state":true});
        backend.execute(root, &session, &input).await?;
        if id == 74 {
            let login = backend.after_login(root, &session, id).await?.unwrap();
            assert!(login.contains(handoff::PAUSED) && !login.contains("private"));
        }
        let mut next = Backend::new(&backend.base, None)?;
        assert!(binding_hint(root, &session, Some(&next)).contains(handoff::PAUSED));
        let count = calls.lock().unwrap().len();
        assert!(next.execute(root, &session, &check).await.is_err());
        next.typed_message = Some("reply".into());
        for blocked in [
            json!({"code":"await browserUse.close({})", "ensure_page":false}),
            json!({"code":"await browserUse.start({})"}),
            json!({"code":handoff::CHECK, "args":{"submit":true}}),
            json!({"code":"browserUse.saveToVault()"}),
        ] {
            let err = next.execute(root, &session, &blocked).await.unwrap_err();
            assert!(err.to_string().contains(handoff::PAUSED));
        }
        let login = json!({"code":crate::tools::login_links::OPEN,
            "args":{"origin":"https://example.test","ref":"fake"}});
        let err = next
            .open_login_link(root, &session, &login, &Default::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains(handoff::PAUSED));
        assert_eq!(calls.lock().unwrap().len(), count);
        for _ in 0..2 {
            let err = next.execute(root, &session, &check).await.unwrap_err();
            assert!(err.to_string().contains(handoff::PAUSED));
        }
        assert_eq!(calls.lock().unwrap().len(), count + 1);
        calls.lock().unwrap().clear(); // simulated task loss
        next.typed_message = Some("later".into());
        let err = next.execute(root, &session, &check).await.unwrap_err();
        assert!(err.to_string().contains("no longer active"));
        assert!(calls.lock().unwrap().is_empty());
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated local dsb with screenshot attachments"]
async fn live_owned_screenshot_attachment() -> Result<()> {
    let b = Backend::discover()?;
    ensure!(
        b.host_task.is_none() && http::local_start_allowed(&b.base, "") && b.reachable().await,
        "Requires a running, unbound local test endpoint"
    );
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let input = json!({"code":r#"await page.goto('about:blank');
        await page.evaluate(() => {
          document.body.innerHTML = '<main>Local screenshot fixture</main>';
        });
        return await page.screenshot()"#, "state":true, "attach_images":true});
    let result = b.execute_with_images(root, "shot", &input).await;
    if let Some(id) = binding::saved(root, "shot", &b, None)? {
        if b.task_active(id).await? {
            b.execute(
                root,
                "shot",
                &json!({"ensure_page":false,"code":"return (await browserUse.close({})).ok"}),
            )
            .await?;
            ensure!(!b.task_active(id).await?, "Task was not released");
        }
    }
    let result = result?;
    let text = result["content"]
        .as_str()
        .context("No screenshot attached")?;
    ensure!(
        text.contains("Local screenshot fixture"),
        "Missing page text"
    );
    ensure!(!text.contains("iVBOR"), "PNG bytes leaked into text");
    let image = &result["__browser_images"][0];
    ensure!(
        image["mimeType"] == "image/png"
            && image["data"]
                .as_str()
                .is_some_and(|s| s.starts_with("iVBOR")),
        "Expected separate PNG attachment"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires an isolated local dsb and simulated human input"]
async fn live_owned_human_handoff() -> Result<()> {
    let mut b = Backend::discover()?;
    ensure!(
        b.host_task.is_none() && http::local_start_allowed(&b.base, "") && b.reachable().await,
        "Requires a running, unbound local test endpoint"
    );
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let session = uuid::Uuid::new_v4().to_string();
    let id = binding::shell_task(root, &session);
    ensure!(!b.task_active(id).await?, "Test task already in use");
    let result: Result<()> = async {
        b.typed_message = Some("start".into());
        let input = json!({"code":r#"await page.goto('about:blank');
            await page.evaluate(() => {
              document.title = 'same document';
              window.submits = 1;
              document.body.innerHTML = '<main>Verify you are human</main><input value="saved draft">';
            });"#, "state":true});
        let first = b.execute(root, &session, &input).await?;
        ensure!(first.contains(handoff::PAUSED), "No pause: {first}");
        let submit = json!({"code":"await page.evaluate(() => window.submits++)"});
        let check = json!({"code":handoff::CHECK});
        let close = json!({"code":"await browserUse.close({})", "ensure_page":false});
        for attempt in [&submit, &close, &check] {
            let err = b.execute(root, &session, attempt).await.unwrap_err();
            ensure!(err.to_string().contains(handoff::PAUSED), "{err}");
        }
        ensure!(b.task_active(id).await?, "Paused page lost");
        println!("Paused on {id}; submit, close and automatic recheck rejected");
        b.typed_message = Some("early reply".into());
        let err = b.execute(root, &session, &check).await.unwrap_err();
        ensure!(err.to_string().contains("Could not confirm"), "{err}");
        // Only the fixture changes its local page, independently of the model.
        let change = json!({"code":r#"return await page.evaluate(() => {
            const main = document.querySelector('main');
            if (location.href !== 'about:blank' || main.innerText !== 'Verify you are human') return false;
            main.innerText = 'Local fixture completed'; return true;
        })"#, "args":{}, "state":false});
        let update = b.command(id, "run_script", change, Duration::from_secs(10)).await?;
        ensure!(update["data"]["result"] == true, "Local fixture not found");
        ensure!(b.execute(root, &session, &check).await.is_err(), "Reused old reply");
        b.typed_message = Some("confirmed".into());
        let status = b.execute(root, &session, &check).await?;
        ensure!(status.contains("no longer visible") && !status.contains("draft"), "{status}");
        let inspect = json!({"code":r#"return await page.evaluate(() =>
            [document.title, document.querySelector('input').value, window.submits,
            document.querySelector('main').innerText].join('|'))"#});
        let after = b.execute(root, &session, &inspect).await?;
        ensure!(after.contains("same document|saved draft|1|Local fixture completed"), "{after}");
        println!("Resumed on {id}: {after}");
        Ok(())
    }.await;
    if binding::saved(root, &session, &b, None)? == Some(id) && b.task_active(id).await? {
        b.command(id, "close", json!({}), Duration::from_secs(15))
            .await?;
        ensure!(!b.task_active(id).await?, "Test task was not released");
        println!("Released {id}");
    }
    result
}

#[tokio::test]
#[ignore = "uses local dsb and a new visible browser task"]
async fn live_owned_blank_page() -> Result<()> {
    let b = Backend::discover()?;
    ensure!(
        b.host_task.is_none() && http::local_start_allowed(&b.base, ""),
        "Requires an unbound local test endpoint"
    );
    let tmp = tempfile::tempdir()?;
    println!("dsb ready before call: {}", b.reachable().await);
    let run = async |input: Value| b.execute(tmp.path(), "live", &input).await;
    let result: Result<()> = async {
        let first = run(json!({"code":"await page.goto('about:blank'); await page.evaluate(t => document.title = t, browserUse.args.title); return await page.title()", "args":{"title":"dsb-first-call"}})).await?;
        println!("{first}");
        ensure!(first.contains("result: dsb-first-call"), "Title not set");
        let second = run(json!({"code":"return await page.evaluate(() => [location.href, document.title])", "state":true})).await?;
        println!("{second}");
        ensure!(second.contains("about:blank") && second.contains("dsb-first-call"), "Page was not reused");
        Ok(())
    }.await;
    if let Some(id) = binding::saved(tmp.path(), "live", &b, None)? {
        if b.task_active(id).await? {
            println!(
                "{}",
                run(json!({"ensure_page":false,"code":"return (await browserUse.close({})).ok"}))
                    .await?
            );
            ensure!(!b.task_active(id).await?, "Task was not released");
        }
    }
    result
}

/// A one-page local site that counts submissions on the server.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn native_site() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                    break;
                }
                if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let page = if line.starts_with("POST") {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                format!("已收到：{}", String::from_utf8_lossy(&body))
            } else {
                "<!doctype html><meta charset=utf-8><title>native</title><textarea id=name></textarea>\
                 <button id=go onclick=\"fetch('/s',{method:'POST',body:document.getElementById('name').value}).then(r=>r.text()).then(t=>{const p=document.createElement('p');p.id='receipt';p.textContent=t;document.body.append(p)})\">go</button>".into()
            };
            let mut stream = stream;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
        }
    });
    (base, count)
}

/// The native backend with Vault references: the value reaches the page, but
/// the result, logs, errors and dialogs that could echo it never come back.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_native_vault_args_are_withheld() -> Result<()> {
    use deepseek_code_vault::{Entry, Fields, Vault, Zeroizing};
    use std::sync::atomic::Ordering;
    let (base, submissions) = native_site();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let vault = Vault::open(&root)?;
    vault.initialize(Some("fixture passphrase"))?;
    let secret = "fixture-native-secret";
    vault.save(
        &Entry {
            name: "login".into(),
            fields: vec!["token".into()],
            enabled: true,
            ..Entry::default()
        },
        &Fields::from([("token".into(), Zeroizing::new(secret.to_owned()))]),
    )?;
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-vault", &input, false, None).await }
    };
    // Without the turn's Vault access nothing is read and nothing is sent.
    let refused = run(json!({"code":"return 1","args":{"t":"vault://login/token"}}))
        .await
        .unwrap_err();
    ensure!(format!("{refused:#}").contains("Vault access"), "{refused:#}");
    let (typed, thrown, echoed) = crate::tools::vault::scope(Some(vault), async {
        let typed = run(json!({"code":"await page.goto(browserUse.args.url); await page.fill('#name', browserUse.args.t); await page.click('#go'); await page.locator('#receipt').waitFor(); console.log(browserUse.args.t); return await page.locator('#receipt').textContent()",
            "args":{"url":format!("{base}/form"),"t":"vault://login/token"},"state":true})).await;
        let thrown = run(json!({"code":"await page.evaluate((t) => alert(t), browserUse.args.t); throw new Error(browserUse.args.t)",
            "args":{"t":"vault://login/token"},"ensure_page":false})).await;
        let echoed = run(json!({"code":"await page.click('#missing', {timeout: 300})",
            "args":{"t":"vault://login/token"},"ensure_page":false})).await;
        (typed, thrown, echoed)
    })
    .await;
    let typed = typed?;
    let typed = typed.as_str().unwrap();
    println!("{typed}");
    ensure!(typed.contains("The result is withheld") && !typed.contains(secret), "{typed}");
    ensure!(submissions.load(Ordering::SeqCst) == 1, "the value was submitted once");
    let thrown = format!("{:#}", thrown.unwrap_err());
    println!("{thrown}");
    ensure!(thrown.contains("withheld") && !thrown.contains(secret), "{thrown}");
    let echoed = format!("{:#}", echoed.unwrap_err());
    ensure!(echoed.contains("Step click failed (not_found)") && !echoed.contains(secret), "{echoed}");
    // A later call without Vault args sees the page as it is.
    let receipt = run(json!({"code":"return await page.locator('#receipt').textContent()","ensure_page":false})).await?;
    ensure!(receipt.as_str().unwrap().contains(secret), "the page itself shows what it got");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}

/// The native backend against a real Chrome: start, reuse across calls,
/// Busy, recovery check, crash, reopen and close. Needs a non-root user, a
/// display (Xvfb counts) and Chrome (DEEPSEEK_CODE_BROWSER_CHROME or PATH).
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_native_owned_page() -> Result<()> {
    use std::sync::atomic::Ordering;
    let (base, submissions) = native_site();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-native", &input, false, None).await }
    };
    let first = run(json!({"code":"await page.goto(browserUse.args.url); await page.fill('#name', browserUse.args.v); await page.click('#go'); await page.locator('#receipt').waitFor(); return await page.locator('#receipt').textContent()",
        "args":{"url":format!("{base}/form"),"v":"中文 \"q\"\nline"},"state":true})).await?;
    println!("{first}");
    let first = first.as_str().unwrap();
    ensure!(first.contains("Task binding: bound") && first.contains("已收到：中文"), "first call");
    ensure!(first.contains("Page: \"native\"") && first.contains("/form"), "state:true shows URL and title");
    ensure!(submissions.load(Ordering::SeqCst) == 1, "one submission");
    // Reuse: the same page, read-only, no reload and no second submission.
    let second = run(json!({"code":"return await page.locator('#receipt').textContent()","ensure_page":false})).await?;
    ensure!(second.as_str().unwrap().contains("已收到：中文"), "page reused: {second}");
    ensure!(submissions.load(Ordering::SeqCst) == 1, "still one submission");
    // A concurrent call of the same session is Busy and sends nothing.
    let slow = run(json!({"code":"await page.locator('#never').waitFor({timeout: 1500}).catch(() => {}); return 1","ensure_page":false}));
    let racing = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        run(json!({"code":"await page.click('#go'); return 2","ensure_page":false})).await
    };
    let (slow, racing) = tokio::join!(slow, racing);
    slow?;
    let busy = racing.unwrap_err();
    ensure!(classify_failure(&busy) == Some(BrowserFailure::Busy), "{busy:#}");
    ensure!(submissions.load(Ordering::SeqCst) == 1, "busy call sent nothing");
    // An unknown outcome carries a native target, and the fixed check reads the live page.
    let unknown = run(json!({"code":"await page.evaluate(() => new Promise(() => {}))","ensure_page":false,"timeout_ms":1500})).await.unwrap_err();
    ensure!(classify_failure(&unknown) == Some(BrowserFailure::OutcomeUnknown), "{unknown:#}");
    let target = unknown_target(&unknown).cloned().context("native target")?;
    ensure!(native::check_origin(tmp.path(), "live-native", &target).await == OriginCheck::Checked, "origin check");
    // A crashed Chrome: the binding stays, the page is gone, ensure_page:false opens nothing.
    let pid = {
        let paths = browser_use_rs::session::Paths::new(
            &crate::data_layout::DataLayout::from_root(tmp.path()).state_dir("browser-native"),
            &crate::data_layout::DataLayout::from_root(tmp.path()).cache_dir("tool-outputs").join("browser-native"),
            "live-native",
        );
        let controller = browser_use_rs::session::current(&paths).context("controller")?;
        let slot = controller.slot.lock().await;
        slot.as_ref().and_then(browser_use_rs::ControlledPage::pid).context("pid")?
    };
    // SAFETY: the test's own Chrome.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    ensure!(native::check_origin(tmp.path(), "live-native", &target).await == OriginCheck::Closed, "closed after crash");
    let none = run(json!({"code":"return await page.url()","ensure_page":false})).await.unwrap_err();
    ensure!(format!("{none:#}").contains("no_page"), "{none:#}");
    ensure!(native::binding_hint(tmp.path(), "live-native").contains("bound (task_id="), "binding kept");
    // ensure_page opens a fresh page and says so; nothing is replayed.
    let reopened = run(json!({"code":"return await page.url()"})).await?;
    println!("{reopened}");
    ensure!(reopened.as_str().unwrap().contains("about:blank"), "fresh page");
    ensure!(submissions.load(Ordering::SeqCst) == 1, "no replay after reopen");
    let closed = run(json!({"code":"await browserUse.close({}); return 'closed'","ensure_page":false})).await?;
    ensure!(closed.as_str().unwrap().starts_with("closed"), "closed");
    Ok(())
}

#[tokio::test]
async fn the_session_shell_uses_the_browser_task_before_and_after_binding() -> Result<()> {
    let (b, calls) = mock().await;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let before = binding::shell_task(root, "A");
    assert_ne!(before, binding::shell_task(root, "B"));
    b.execute(root, "A", &json!({"code":"return 1"})).await?;
    assert_eq!(calls.lock().unwrap()[0]["id"], before.to_string());
    assert_eq!(binding::shell_task(root, "A"), before);
    // A task handed over explicitly replaces the default.
    b.execute(root, "B", &json!({"code":"return 1","task_id":72})).await?;
    assert_eq!(binding::shell_task(root, "B"), 72);
    Ok(())
}

#[test]
fn a_task_set_for_a_shell_is_not_a_host_binding() {
    let get = |pairs: &'static [(&str, &str)]| {
        host_task(move |key| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| v.to_string()))
    };
    assert_eq!(get(&[]), None);
    assert_eq!(get(&[("DSB_TASK_ID", "7")]).as_deref(), Some("7"));
    assert_eq!(get(&[("DSB_TASK_ID", "7"), ("DCL_SHELL_DSB_TASK_ID", "7")]), None);
    assert_eq!(
        get(&[("DSB_TASK_ID", "8"), ("DCL_SHELL_DSB_TASK_ID", "7")]).as_deref(),
        Some("8")
    );
}

#[ignore = "the dsb backend: removed in Task 9"]
#[cfg(unix)]
#[tokio::test]
async fn every_session_shell_exports_the_browser_task() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let cwd = tmp.path().to_str().unwrap();
    let task = binding::shell_task(tmp.path(), "A").to_string();
    for shell in ["brush", "bash"] {
        let input = json!({"command":"sh -c 'echo task=$DSB_TASK_ID'","shell":shell});
        let run = crate::tools::tool_bash_async(input, cwd);
        let owner = Some((tmp.path().to_path_buf(), "A".to_owned()));
        let out = crate::tools::background_shell::scope(owner, run).await?;
        assert!(out.to_string().contains(&format!("task={task}")), "{shell}: {out}");
    }
    Ok(())
}

/// PSS and swap (KiB) of one process, from smaps_rollup.
#[cfg(target_os = "linux")]
fn pss_kib(pid: u32) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
    };
    Some((field("Pss:")?, field("Swap:").unwrap_or(0)))
}

/// Summed PSS and swap (KiB) and process count of a process group.
#[cfg(target_os = "linux")]
fn group_pss_kib(pgid: u32) -> (u64, u64, usize) {
    let mut total = (0, 0, 0);
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else { continue };
        if rest.split_whitespace().nth(2).and_then(|g| g.parse::<u32>().ok()) != Some(pgid) {
            continue;
        }
        if let Some((pss, swap)) = pss_kib(pid) {
            total = (total.0 + pss, total.1 + swap, total.2 + 1);
        }
    }
    total
}

/// Native latency and memory samples for the acceptance record (phase D).
/// Writes raw samples and a summary to BROWSER_NATIVE_BENCH_OUT. Same entry
/// as an approved Browser call (`native::execute`), local page, real Chrome.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "benchmark: needs a real Chrome and a display"]
async fn bench_native_latency_and_memory() -> Result<()> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Instant;
    let out = std::env::var("BROWSER_NATIVE_BENCH_OUT").context("BROWSER_NATIVE_BENCH_OUT")?;
    let cold_runs: usize = std::env::var("BENCH_COLD").ok().and_then(|v| v.parse().ok()).unwrap_or(7);
    let warm_rounds: usize = std::env::var("BENCH_WARM").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    let (base, submissions) = native_site();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let me = std::process::id();
    let run = |session: String, input: Value| {
        let root = root.clone();
        async move { native::execute(&root, &session, &input, false, None).await }
    };
    let chrome_pid = |session: &str| {
        let layout = crate::data_layout::DataLayout::from_root(&root);
        let paths = browser_use_rs::session::Paths::new(
            &layout.state_dir("browser-native"),
            &layout.cache_dir("tool-outputs").join("browser-native"),
            session,
        );
        browser_use_rs::session::current(&paths)
    };
    let form_url = format!("{base}/form");
    // Warm the process itself (allocator, TLS, runtime) without any Browser use.
    let _ = run("bench-help".into(), json!({"code":"return browserUse.help()","ensure_page":false})).await?;
    let before = pss_kib(me).context("self pss")?;

    // Cold: a new session each time; from dispatch to the first title.
    let mut cold = Vec::new();
    for i in 0..cold_runs {
        let session = format!("bench-cold-{i}");
        let start = Instant::now();
        let result = run(session.clone(), json!({"code":"await page.goto(browserUse.args.url); return await page.title()","args":{"url":form_url}})).await;
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let ok = result.as_ref().is_ok_and(|v| v.to_string().contains("native"));
        cold.push(json!({"ms": ms, "ok": ok}));
        run(session, json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    }

    // Warm: one session, warmed up, then the four operations alternated.
    let warm = "bench-warm".to_string();
    run(warm.clone(), json!({"code":"await page.goto(browserUse.args.url); return await page.title()","args":{"url":form_url}})).await?;
    let pid = {
        let controller = chrome_pid(&warm).context("controller")?;
        let slot = controller.slot.lock().await;
        slot.as_ref().and_then(browser_use_rs::ControlledPage::pid).context("pid")?
    };
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let idle_self = pss_kib(me).context("self pss")?;
    let idle_chrome = group_pss_kib(pid);
    let ops: [(&str, Value, &str); 4] = [
        ("empty", json!({"code":"return 1","ensure_page":false}), "1"),
        ("title", json!({"code":"return await page.title()","ensure_page":false}), "native"),
        ("form", json!({"code":"await page.goto(browserUse.args.url); await page.fill('#name', browserUse.args.v); await page.click('#go'); await page.locator('#receipt').waitFor(); return await page.locator('#receipt').textContent()","args":{"url":form_url,"v":"bench"},"ensure_page":false}), "已收到：bench"),
        ("screenshot", json!({"code":"return await page.screenshot()","ensure_page":false}), ".png"),
    ];
    for _ in 0..3 {
        for (_, input, _) in &ops {
            run(warm.clone(), input.clone()).await?;
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let peak_self = Arc::new(AtomicU64::new(0));
    let peak_chrome = Arc::new(AtomicU64::new(0));
    let sampler = {
        let (stop, peak_self, peak_chrome) = (stop.clone(), peak_self.clone(), peak_chrome.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                if let Some((pss, _)) = pss_kib(me) {
                    peak_self.fetch_max(pss, Ordering::SeqCst);
                }
                peak_chrome.fetch_max(group_pss_kib(pid).0, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        })
    };
    let forms_before = submissions.load(Ordering::SeqCst);
    let mut warm_samples: std::collections::BTreeMap<&str, Vec<Value>> = Default::default();
    for _ in 0..warm_rounds {
        for (name, input, expect) in &ops {
            let start = Instant::now();
            let result = run(warm.clone(), input.clone()).await;
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let ok = result.as_ref().is_ok_and(|v| v.to_string().contains(expect));
            warm_samples.entry(name).or_default().push(json!({"ms": ms, "ok": ok}));
        }
    }
    stop.store(true, Ordering::SeqCst);
    sampler.join().ok();
    let forms = submissions.load(Ordering::SeqCst) - forms_before;
    let after_close = {
        run(warm.clone(), json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        pss_kib(me)
    };
    let stats = |samples: &[Value]| {
        let mut ms: Vec<f64> = samples.iter().filter(|s| s["ok"] == true).filter_map(|s| s["ms"].as_f64()).collect();
        ms.sort_by(f64::total_cmp);
        let pick = |q: f64| if ms.is_empty() { None } else { Some(ms[((ms.len() - 1) as f64 * q).round() as usize]) };
        json!({"n": samples.len(), "ok": ms.len(), "p50_ms": pick(0.5), "p95_ms": pick(0.95), "min_ms": ms.first(), "max_ms": ms.last()})
    };
    let report = json!({
        "chrome": std::env::var("DEEPSEEK_CODE_BROWSER_CHROME").ok(),
        "headless": std::env::var(native::HEADLESS_ENV).ok(),
        "cold": {"summary": stats(&cold), "samples": cold},
        "warm": warm_samples.iter().map(|(k, v)| (k.to_string(), json!({"summary": stats(v), "samples": v}))).collect::<serde_json::Map<_, _>>(),
        "form_submissions_in_warm_rounds": forms,
        "memory_kib": {
            "self_before_browser": {"pss": before.0, "swap": before.1},
            "self_idle_with_page": {"pss": idle_self.0, "swap": idle_self.1},
            "self_peak_sampled": peak_self.load(Ordering::SeqCst),
            "self_after_close": after_close.map(|(pss, swap)| json!({"pss": pss, "swap": swap})),
            "chrome_idle": {"pss": idle_chrome.0, "swap": idle_chrome.1, "processes": idle_chrome.2},
            "chrome_peak_sampled": peak_chrome.load(Ordering::SeqCst),
        },
    });
    std::fs::write(&out, serde_json::to_string_pretty(&report)?)?;
    ensure!(forms == warm_rounds, "one submission per form round: {forms}");
    Ok(())
}

/// v2 Task 2 on the fixture site: what the model sees of addresses, field
/// values, sign-in steps and failures.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_privacy_sign_in_and_outcomes() -> Result<()> {
    use deepseek_code_vault::{Entry, Fields, Vault, Zeroizing};
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2", &input, false, None).await }
    };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };

    // Addresses: business parameters and routes stay, credentials never show,
    // in results, page state, logs, failures and spill files alike.
    let url = site.url("/sensitive?q=rust&page=2&session=SECRETSESSION42&code=SECRETCODE1&state=SECRETSTATE1#access_token=SECRETFRAG9");
    let seen = run(json!({"code":"await page.goto(browserUse.args.url); const href = await page.url(); console.log(href); return {href, inPage: await page.evaluate(() => location.href), state: await browserUse.getBrowserState(), zbig: 'x'.repeat(5000) + href}",
        "args":{"url":url}})).await;
    let seen = text(&seen);
    println!("{}", &seen[..seen.len().min(900)]);
    ensure!(!seen.contains("SECRET"), "no secret in the result: {seen}");
    ensure!(seen.contains("q=rust&page=2"), "business parameters stay");
    ensure!(seen.contains("session={browser.env.session}"), "the session became a variable");
    let spill = seen.split_once("full output: ").map(|(_, p)| p.trim_end_matches(']').to_owned()).context("spilled")?;
    let saved = std::fs::read_to_string(&spill)?;
    let leak: Vec<_> = saved.match_indices("SECRET").map(|(i, _)| &saved[i.saturating_sub(120)..(i + 40).min(saved.len())]).collect();
    ensure!(leak.is_empty(), "nor in the spill file: {leak:?}");
    let failed = text(&run(json!({"code":"await page.click('#broken'); await page.click('#missing', {timeout: 300})","ensure_page":false})).await);
    ensure!(!failed.contains("SECRET") && failed.contains("NOT_DISPATCHED"), "{failed}");
    // The variable takes the real value back to the same page, nowhere else.
    let back = run(json!({"code":"await page.goto(browserUse.args.url); return await page.evaluate(() => new URLSearchParams(location.search).get('session') === 'SECRETSESSION42')",
        "args":{"url":site.url("/sensitive?q=go&page=3&session={browser.env.session}")},"ensure_page":false})).await;
    ensure!(text(&back) == "true", "{}", text(&back));
    let elsewhere = text(&run(json!({"code":"await page.goto(browserUse.args.url)",
        "args":{"url":site.other_url("/sensitive?session={browser.env.session}")},"ensure_page":false})).await);
    ensure!(elsewhere.contains("VARIABLE_MISUSE") && !elsewhere.contains("SECRET"), "{elsewhere}");

    // A typed value never names its field in the page state.
    let named = text(&run(json!({"code":"await page.goto(browserUse.args.url); await page.evaluate(() => { const i = document.createElement('input'); i.id = 'bare'; document.body.prepend(i); }); await page.fill('#bare', 'typed-private-value'); return await browserUse.getBrowserState({includeElements:true})",
        "args":{"url":site.url("/form")},"ensure_page":false})).await);
    ensure!(named.contains("\"elements\"") && !named.contains("typed-private-value"), "{named}");

    // Sign-in steps, as fixed words, without a model reading the page.
    let state = |code: &'static str| {
        let run = &run;
        async move { text(&run(json!({"code": format!("{code}; return await browserUse.signInState()"), "ensure_page": false})).await) }
    };
    let s = text(&run(json!({"code":"await page.goto(browserUse.args.url); return await browserUse.signInState()","args":{"url":site.url("/login")},"ensure_page":false})).await);
    ensure!(s.contains("account_required"), "{s}");
    let s = state("await page.fill('#account', 'alice'); await page.click('#next'); await page.locator('#password').waitFor()").await;
    ensure!(s.contains("password_required"), "{s}");
    let s = state("await page.fill('#password', 'wrong'); await page.click('#signin'); await page.locator('[role=alert]').waitFor()").await;
    ensure!(s.contains("credentials_rejected"), "{s}");
    let s = state("await page.fill('#password', 'right-pass'); await page.click('#signin'); await page.locator('.digit').first().waitFor()").await;
    ensure!(s.contains("sms_verification_required"), "six boxes and a phone: {s}");
    let s = state("for (let i = 0; i < 6; i++) await page.locator('.digit').nth(i).fill('9'); await page.click('#verify'); await page.locator('[role=alert]').waitFor()").await;
    ensure!(s.contains("verification_rejected"), "{s}");
    let s = text(&run(json!({"code":"await page.goto(browserUse.args.url).catch(() => {}); return await browserUse.signInState()","args":{"url":site.url("/challenge")},"ensure_page":false})).await);
    ensure!(s.contains("human_verification_required"), "{s}");
    let s = text(&run(json!({"code":"await page.goto(browserUse.args.url); return await browserUse.signInState()","args":{"url":site.url("/list")},"ensure_page":false})).await);
    ensure!(s.contains("sign_in_form_not_detected"), "never 'signed in' from a missing form: {s}");

    // A Vault call reports where the sign-in stands, and nothing else.
    let vault = Vault::open(&root)?;
    vault.initialize(Some("fixture passphrase"))?;
    vault.save(
        &Entry { name: "site".into(), fields: vec!["user".into()], enabled: true, ..Entry::default() },
        &Fields::from([("user".into(), Zeroizing::new("alice".to_owned()))]),
    )?;
    let vaulted = crate::tools::vault::scope(Some(vault), async {
        run(json!({"code":"await page.goto(browserUse.args.url); await page.fill('#account', browserUse.args.u); await page.click('#next'); await page.locator('#password').waitFor()",
            "args":{"url":site.url("/login"),"u":"vault://site/user"},"ensure_page":false})).await
    })
    .await;
    let vaulted = text(&vaulted);
    println!("{vaulted}");
    ensure!(vaulted.contains("Sign-in state: password_required") && !vaulted.contains("alice"), "{vaulted}");
    ensure!(site.count("login") == 5, "each step was sent once: {}", site.count("login"));

    // A read that fails is a read failure, not an unknown outcome.
    let read = run(json!({"code":"return await page.locator('#nothing').textContent({timeout: 300})","ensure_page":false})).await;
    let read_text = text(&read);
    ensure!(read.as_ref().err().is_some_and(|e| classify_failure(e).is_none()) && read_text.contains("READ_FAILED"), "{read_text}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}

/// v2 Task 3 through the Browser tool: a compact snapshot with references,
/// a frame of another site acted on by reference, nothing secret shown.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_snapshot_refs_and_frames() -> Result<()> {
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2s", &input, false, None).await }
    };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };
    let snap = text(&run(json!({"code":"await page.goto(browserUse.args.url); await page.click('#cancel'); await page.evaluate(() => { const p = document.createElement('p'); p.textContent = 'Your token: sk-live-PAGETOKEN12345 (keep it safe)'; document.querySelector('main').append(p); }); return await browserUse.snapshot()",
        "args":{"url":site.url("/checkout")}})).await);
    println!("{snap}");
    ensure!(!snap.contains("FIXTURESECRET") && !snap.contains("PAGETOKEN"), "{snap}");
    ensure!(snap.contains("Your token: [hidden] (keep it safe)"), "{snap}");
    ensure!(snap.contains("frame \"Terms\" (other site):"), "{snap}");
    let agree = snap
        .lines()
        .find(|l| l.contains("checkbox \"I agree to the terms\""))
        .and_then(|l| l.trim().split(' ').next())
        .context("a reference for the terms box")?
        .to_owned();
    let done = text(&run(json!({"code": format!("await page.check('{agree}'); return await page.frameLocator('#terms').locator('#terms-state').textContent()"), "ensure_page": false})).await);
    ensure!(done.contains("agreed"), "{done}");
    // A reference whose element is gone is refused, and nothing is done.
    let stale = text(&run(json!({"code": format!("await page.goto(browserUse.args.url); await page.click('{agree}')"), "args":{"url":site.url("/checkout")}, "ensure_page": false})).await);
    ensure!(stale.contains("STALE_REF") && stale.contains("NOT_DISPATCHED"), "{stale}");
    ensure!(site.count("order") == 0);
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}


/// v2 Task 5: compact results by default, more on request, and diagnostics
/// that count without keeping page content.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_compact_output_and_stats() -> Result<()> {
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2c", &input, false, None).await }
    };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };
    // The first call names the new binding once; later calls only answer.
    let first = text(&run(json!({"code":"await page.goto(browserUse.args.url)","args":{"url":site.url("/form")}})).await);
    ensure!(first.starts_with("Task binding: bound") && first.ends_with("\nOK"), "{first}");
    let plain = text(&run(json!({"code":"await page.fill('#name', 'x')","ensure_page":false})).await);
    ensure!(plain == "OK", "{plain}");
    let title = text(&run(json!({"code":"return await page.title()","ensure_page":false})).await);
    ensure!(title == "Contact form", "{title}");
    let data = text(&run(json!({"code":"return {a: 1, b: 'two'}","ensure_page":false})).await);
    ensure!(data == r#"{"a":1,"b":"two"}"#, "{data}");
    let missing = text(&run(json!({"code":"await page.click('#missing', {timeout: 300})","ensure_page":false})).await);
    ensure!(missing.starts_with("NOT_DISPATCHED (not_found): click: ") && !missing.contains("run_script") && !missing.contains("Task binding"), "{missing}");
    let normal = text(&run(json!({"code":"return 1","ensure_page":false,"output":"normal"})).await);
    ensure!(normal.contains("run_script OK") && normal.contains("Task binding: bound") && !normal.contains("steps"), "{normal}");
    let debug = text(&run(json!({"code":"return 1","ensure_page":false,"output":"debug"})).await);
    ensure!(debug.contains("run_script OK") && debug.contains("stats:") && debug.contains("browser_steps"), "{debug}");
    let help = text(&run(json!({"code":"return browserUse.help('frames')","ensure_page":false})).await);
    ensure!(help.contains("frameLocator") && help.contains("other site"), "{help}");
    let table = crate::tools::browser_stats(&root, Some("live-v2c"), false)?;
    println!("{table}");
    ensure!(table.contains("Tool calls") && table.contains("Browser diagnostics"), "{table}");
    let stats: Value = serde_json::from_str(&crate::tools::browser_stats(&root, None, true)?)?;
    ensure!(stats["tool_calls"].as_u64() == Some(8), "{stats}");
    ensure!(stats["failed_calls"].as_u64() == Some(1) && stats["page"]["browser_steps"].as_u64() == Some(4), "{stats}");
    ensure!(!serde_json::to_string(&stats)?.contains("form"), "no addresses or content: {stats}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}

/// v2 Task 6 through the Browser tool: a persistent profile keeps a sign-in
/// across close, the session remembers its choice, `dcl browser profiles`
/// lists it, and deletion waits for an explicit request.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_profiles_through_the_tool() -> Result<()> {
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2p", &input, false, None).await }
    };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };
    let set = text(&run(json!({"code":"await page.goto(browserUse.args.url); return (await browserUse.status()).profile","args":{"url":site.url("/cookie/set")},"profile":"shop"})).await);
    ensure!(set.ends_with("shop"), "{set}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    let back = text(&run(json!({"code":"await page.goto(browserUse.args.url); return await page.textContent('#cookie')","args":{"url":site.url("/cookie/get")}})).await);
    ensure!(back == "persisted", "the profile kept the cookie: {back}");
    let mismatch = text(&run(json!({"code":"return 1","profile":"temporary"})).await);
    ensure!(mismatch.contains("PROFILE_MISMATCH"), "{mismatch}");
    let listed = crate::tools::browser_profiles(&root, false)?;
    ensure!(listed.contains("shop") && listed.contains("in use"), "{listed}");
    ensure!(crate::tools::browser_delete_profile(&root, "shop").is_err(), "not while in use");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    crate::tools::browser_delete_profile(&root, "shop")?;
    ensure!(!crate::tools::browser_profiles(&root, false)?.contains("shop"));
    Ok(())
}

/// v2 Task 7 through the Browser tool: screenshots taken in a call come back
/// as images only when asked for, and page events are readable.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_attachments_and_events() -> Result<()> {
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2e", &input, false, None).await }
    };
    let plain = run(json!({"code":"await page.goto(browserUse.args.url); await page.screenshot(); return 1","args":{"url":site.url("/form")}})).await?;
    ensure!(plain.is_string(), "no images unless asked: {plain}");
    let shown = run(json!({"code":"await page.screenshot(); await page.locator('#name').screenshot(); await page.screenshot(); return 1","ensure_page":false,"attach_images":true})).await?;
    let images = shown["__browser_images"].as_array().cloned().unwrap_or_default();
    ensure!(images.len() == 2, "the last two screenshots: {shown}");
    ensure!(images.iter().all(|i| i["mimeType"] == "image/png"), "{shown}");
    // A path a script returns is never read as an image.
    let returned = run(json!({"code":"return {path: '/etc/hostname'}","ensure_page":false,"attach_images":true})).await?;
    ensure!(returned.is_string(), "{returned}");
    let events = run(json!({"code":"await page.evaluate(() => console.log('ready')); return (await browserUse.events({types: ['console']})).events.map(e => e.text)","ensure_page":false})).await?;
    ensure!(events.as_str().unwrap_or_default().contains("ready"), "{events}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}

/// v2 Task 7: the person's `dcl browser extensions` settings reach a
/// persistent profile's browser, scripts open the extension's pages, and
/// Vault values stay out of a browser with an extension that is not trusted.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_v2_extensions_through_the_tool() -> Result<()> {
    use deepseek_code_vault::{Entry, Fields, Vault, Zeroizing};
    let site = browser_fixtures::start();
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().to_path_buf();
    let ext = tmp.path().join("notes");
    std::fs::create_dir_all(&ext)?;
    for entry in std::fs::read_dir(browser_fixtures::extension_dir("notes"))?.flatten() {
        std::fs::copy(entry.path(), ext.join(entry.file_name()))?;
    }
    let added = crate::tools::browser_extensions(&root, "add", Some("ext"), Some(ext.to_str().unwrap()), false)?;
    ensure!(added.contains("Added the extension"), "{added}");
    let listed = crate::tools::browser_extensions(&root, "list", Some("ext"), None, false)?;
    ensure!(listed.contains("extensions on") && listed.contains("(on)"), "{listed}");
    let run = |input: Value| {
        let root = root.clone();
        async move { native::execute(&root, "live-v2x", &input, false, None).await }
    };
    let text = |r: &Result<Value>| match r {
        Ok(v) => v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()),
        Err(e) => format!("{e:#}"),
    };
    let note = text(&run(json!({"code":"const list = await browserUse.extensions(); await browserUse.openExtensionPage({id: list.extensions[0].id}); await page.fill('#note', 'kept'); await page.click('#save'); await page.getByText('saved: kept').waitFor(); return list.extensions[0].name","profile":"ext"})).await);
    ensure!(note.ends_with("Fixture Notes"), "{note}");
    let vault = Vault::open(&root)?;
    vault.initialize(Some("fixture passphrase"))?;
    vault.save(
        &Entry { name: "login".into(), fields: vec!["token".into()], enabled: true, ..Entry::default() },
        &Fields::from([("token".into(), Zeroizing::new("fixture-secret".to_owned()))]),
    )?;
    let refused = crate::tools::vault::scope(Some(vault), async {
        text(&run(json!({"code":"await page.goto(browserUse.args.url); await page.fill('#name', browserUse.args.t)","args":{"url":site.url("/form"),"t":"vault://login/token"},"ensure_page":false})).await)
    })
    .await;
    ensure!(refused.contains("VAULT_EXTENSIONS") && refused.contains("Fixture Notes") && !refused.contains("fixture-secret"), "{refused}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    let off = crate::tools::browser_extensions(&root, "off", Some("ext"), None, false)?;
    ensure!(off.contains("without extensions"), "{off}");
    let none = text(&run(json!({"code":"return (await browserUse.extensions()).available","profile":"ext"})).await);
    ensure!(none.ends_with("false"), "{none}");
    run(json!({"code":"await browserUse.close({}); return 1","ensure_page":false})).await?;
    Ok(())
}
