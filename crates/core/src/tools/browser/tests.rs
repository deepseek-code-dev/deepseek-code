use super::*;
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<Value>>>;

pub(crate) async fn mock() -> (Backend, Calls) {
    async fn tasks(State(calls): State<Calls>) -> Json<Value> {
        let mut tasks = vec![json!({"id":72}), json!({"id":"9007199254740993"})];
        for call in calls.lock().unwrap().iter() {
            if call["method"] == "start" && call["id"] != "13" {
                tasks.push(json!({"id":call["id"]}));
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
            "return await page.url()" => json!({"result":"about:blank"}),
            "return 'large'" => json!({"result":"界".repeat(5000),"steps":["noise"]}),
            "throw Error('oops')" => {
                return Json(json!({"ok":false,"msg":"oops","data":{
                    "failedStep":{"step":2,"method":"script"},"actionStatus":"unknown"
                }}));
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
    let schema = definition().input_schema;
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
    }
    assert_eq!(calls.lock().unwrap().len(), 2);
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
