//! A real managed shell wakes another turn, not just another tool iteration.
use super::{cli, mock};
use axum::{
    routing::{get, post},
    Json, Router,
};
use deepseek_code_core::native_engine::request_recording::request_body;
use serde_json::{json, Value};
use std::{
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};

fn call(index: usize, name: &str, args: Value) -> Vec<Value> {
    let mut events = mock::tool(index);
    events[2]["item"]["name"] = json!(name);
    events[2]["item"]["arguments"] = json!(args.to_string());
    events[3]["response"]["output"][1] = events[2]["item"].clone();
    events
}

fn browser(index: usize) -> Vec<Value> {
    call(
        index,
        "Browser",
        json!({"code":"return await page.title()"}),
    )
}

type Calls = Arc<Mutex<Vec<Value>>>;

async fn dsb(on_script: impl Fn(usize) + Clone + Send + Sync + 'static) -> (String, Calls) {
    let calls = Calls::default();
    let tasks = calls.clone();
    let seen = calls.clone();
    let app = Router::new()
        .route(
            "/playwright/health",
            get(|| async { Json(json!({"ok":true,"data":{"name":"playwright-server"}})) }),
        )
        .route(
            "/playwright/tasks",
            get(move || async move {
                let active = tasks
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|c| c["method"] == "start")
                    .map(|c| json!({"id":c["id"]}))
                    .collect::<Vec<_>>();
                Json(json!({"ok":true,"data":{"tasks":active}}))
            }),
        )
        .route(
            "/playwright/command",
            post(move |Json(body): Json<Value>| async move {
                let mut calls = seen.lock().unwrap();
                if body["method"] == "run_script" {
                    on_script(calls.iter().filter(|c| c["method"] == "run_script").count());
                }
                calls.push(body);
                Json(json!({"ok":true,"data":{"result":"fixture-title"}}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, calls)
}

struct Session {
    root: tempfile::TempDir,
    id: String,
    endpoint: String,
    calls: Calls,
    server: mock::Server,
}

impl Session {
    async fn new(script: Vec<Vec<Value>>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let server = mock::Server::start(None, script).await;
        let (endpoint, calls) = dsb(|_| {}).await;
        deepseek_code_core::data_layout::write_config_file(root.path().join("data/config/providers.json"), json!([{
            "id":"fixture","name":"Fixture","base_url":server.base,"api_key":"fixture","api_format":"openai","builtin_id":"openai","enabled":true,
            "models":[{"id":"gpt-5.4","name":"Fixture","api":"openai-codex-responses","enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false}]
        }]).to_string()).unwrap();
        Self {
            root,
            id: uuid::Uuid::new_v4().to_string(),
            endpoint,
            calls,
            server,
        }
    }

    async fn run(&self, mode: &str, resume: bool, prompt: &str) -> usize {
        let mut cmd = cli(&self.root.path().join("data"));
        cmd.env("DSB_BASE_URL", &self.endpoint)
            .env_remove("DSB_TASK_ID")
            .env("DEEPSEEK_CODE_RESPONSES_TRANSPORT", mode)
            .arg("--path")
            .arg(self.root.path())
            .args([
                "--provider",
                "fixture",
                "--model",
                "gpt-5.4",
                "--effort",
                "xhigh",
                "--yolo",
                "--record-requests",
                if resume { "--resume" } else { "--session-id" },
                &self.id,
            ]);
        if prompt == "/compact" {
            cmd.args(["query", "-p", prompt]);
        } else {
            cmd.args(["--print", "--output-format", "stream-json", prompt]);
        }
        let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
            .await
            .unwrap()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(
            out.status.success(),
            "{}\n{stdout}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|frame| frame["type"] == "result" && frame["is_error"] == false)
            .count()
    }

    fn binding(&self, scripts: usize) -> String {
        let calls = self.calls.lock().unwrap();
        assert_eq!(calls.len(), scripts + 1, "{calls:?}");
        assert_eq!(calls[0]["method"], "start");
        assert!(calls[1..]
            .iter()
            .all(|c| c["method"] == "run_script" && c["id"] == calls[0]["id"]));
        format!(
            "Task binding: bound (task_id={})",
            calls[0]["id"].as_str().unwrap()
        )
    }
}

fn background_job() -> Vec<Value> {
    call(
        2,
        "Bash",
        json!({"command":"sleep 1; echo finished", "run_in_background":true,
        "description":"prefix fixture", "shell":if cfg!(windows) {"bash"} else {"sh"}}),
    )
}

fn compact() -> Vec<Value> {
    vec![json!({"object":"response.compaction","output":[
        {"type":"compaction","id":"compact-test","encrypted_content":"fixture-context"}
    ]})]
}

fn assert_deep_policy(input: &Value) {
    assert_eq!(input[0]["role"], "developer");
    assert_eq!(input.to_string().matches("# Execution Policy").count(), 1);
    let developer = input[0].to_string();
    let (_, policy) = developer.split_once("# Execution Policy").unwrap();
    assert!(policy.contains("You are in deep reasoning mode."));
    assert!(policy.contains("Work autonomously"));
    assert!(policy.contains("Do not ask for confirmation"));
    assert!(!developer.contains("MUST ask for user confirmation"));
}

async fn exercise(mode: &str) {
    let steps = vec![
        browser(0),
        browser(1),
        background_job(),
        mock::answer(),
        mock::answer(),
    ];
    let session = Session::new(steps.clone()).await;
    assert_eq!(
        session
            .run(mode, false, "Which format should I use for the page title?")
            .await,
        2
    );
    let binding = session.binding(2);
    let dir = session
        .root
        .path()
        .join("data/diagnostics/request-records")
        .join(&session.id);
    let mut records = fs::read_dir(dir)
        .unwrap()
        .map(|p| p.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".meta.json"))
        .collect::<Vec<_>>();
    records.sort();
    let full: Vec<Value> = records
        .iter()
        .map(|p| serde_json::from_slice(&request_body(p).unwrap()).unwrap())
        .collect();
    let log = session.server.log.lock().unwrap();
    assert_eq!(log.sends.len(), steps.len());
    assert_eq!(full.len(), steps.len());
    assert!(full[4]["input"].to_string().contains("<task-notification>"));
    let mut prefix = vec![];
    for (i, (request, send)) in full.iter().zip(&log.sends).enumerate() {
        assert_deep_policy(&request["input"]);
        let incremental = mode == "auto" && i != 0;
        assert_eq!(send.socket, (mode == "auto").then_some(1));
        assert_eq!(request["reasoning"]["effort"], "xhigh");
        for field in ["instructions", "tools", "prompt_cache_key"] {
            let initial = serde_json::to_vec(&full[0][field]).unwrap();
            assert!(
                serde_json::to_vec(&request[field]).unwrap() == initial,
                "request {i}: {field} changed"
            );
            assert!(
                serde_json::to_vec(&send.body[field]).unwrap() == initial,
                "wire {i}: {field} changed"
            );
        }
        let input = request["input"].as_array().unwrap();
        let suffix = input
            .strip_prefix(prefix.as_slice())
            .unwrap_or_else(|| panic!("request {i}: input changed"));
        assert!(!suffix.is_empty());
        if incremental {
            assert_eq!(
                send.body["previous_response_id"],
                steps[i - 1].last().unwrap()["response"]["id"]
            );
            assert_eq!(send.body["input"], json!(suffix));
        } else {
            assert!(send.body.get("previous_response_id").is_none());
            assert_eq!(send.body["input"], request["input"]);
        }
        if matches!(i, 1 | 2) {
            assert!(suffix.iter().any(|v| v["type"] == "function_call_output"
                && v["output"].to_string().contains(&binding)));
        }
        prefix = input.clone();
        prefix.extend(
            steps[i].last().unwrap()["response"]["output"]
                .as_array()
                .unwrap()
                .iter()
                .cloned(),
        );
    }
}

#[ignore = "the dsb backend: reworked in Task 9"]
#[tokio::test]
async fn browser_and_notification_websocket() {
    exercise("auto").await;
}

#[ignore = "the dsb backend: reworked in Task 9"]
#[tokio::test]
async fn browser_and_notification_http() {
    exercise("http").await;
}

mod goal;

#[tokio::test]
async fn write_receipts_keep_the_next_turn_incremental() {
    let write = |i, path: &str| {
        let patch = format!("*** Begin Patch\n*** Add File: {path}\n+fixture\n*** End Patch");
        call(i, "ApplyPatch", json!({"patch":patch}))
    };
    let session = Session::new(vec![
        write(0, "work/repo/first.txt"),
        write(1, "work/repo/second.txt"),
        background_job(),
        mock::answer(),
        mock::answer(),
        mock::answer(),
    ])
    .await;
    // Deeper than a direct child, which the first message already lists.
    let repo = session.root.path().join("work/repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join(".agents/experience")).unwrap();
    fs::write(
        repo.join(".agents/experience/fix.md"),
        "---\nname: old-fix\ndescription: private symptom\n---\nBody\n",
    )
    .unwrap();
    assert_eq!(session.run("auto", false, "Write both files").await, 2);
    assert_eq!(session.run("http", true, "Review the work").await, 1);
    let log = session.server.log.lock().unwrap();
    assert_eq!(log.sends.len(), 6);
    let sends = &log.sends;
    let marker = "Direct file writes";
    for (i, path) in [(1, "first.txt"), (2, "second.txt")] {
        let input = &sends[i].body["input"];
        let receipt = input.as_array().unwrap().last().unwrap().to_string();
        assert!(
            receipt.contains(marker) && receipt.contains(path),
            "{receipt}"
        );
        assert_eq!(receipt.contains("save new Experience in"), i == 1);
        // The project is named once; its records stay out of saved history.
        assert_eq!(receipt.contains("has its own Experience in"), i == 1);
        assert!(!receipt.contains("private symptom"));
    }
    let wake = &sends[4];
    assert_eq!(wake.socket, Some(1));
    assert_eq!(wake.body["previous_response_id"], "resp_final");
    let delta = wake.body["input"].to_string();
    assert!(delta.contains("<task-notification>") && !delta.contains(marker));
    let resumed = sends[5].body["input"].as_array().unwrap();
    let receipts: Vec<_> = resumed
        .iter()
        .filter(|item| item.to_string().contains(marker))
        .collect();
    assert_eq!(receipts.len(), 2);
    for (i, receipt) in receipts.into_iter().enumerate() {
        assert_eq!(
            Some(receipt),
            sends[i + 1].body["input"].as_array().unwrap().last()
        );
    }
    assert!(resumed
        .last()
        .unwrap()
        .to_string()
        .contains("Review the work"));
}

#[ignore = "the dsb backend: reworked in Task 9"]
#[tokio::test]
async fn notification_after_mid_turn_compaction_keeps_the_new_prefix() {
    let mut first = browser(0);
    first[3]["response"]["usage"]["input_tokens"] = json!(125000);
    first[3]["response"]["usage"]["total_tokens"] = json!(125007);
    let session = Session::new(vec![
        first,
        compact(),
        browser(1),
        background_job(),
        mock::answer(),
        mock::answer(),
    ])
    .await;
    assert_eq!(
        session
            .run("auto", false, "Which format should I use?")
            .await,
        2
    );
    let binding = session.binding(2);
    let log = session.server.log.lock().unwrap();
    assert_eq!(log.sends.len(), 6);
    let after = &log.sends[2].body;
    assert!(after["input"].to_string().contains("fixture-context"));
    assert!(after["input"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string()
        .contains(&binding));
    assert_deep_policy(&after["input"]);
    let wake = &log.sends[5].body;
    assert!(wake["input"].to_string().contains("<task-notification>"));
    assert_eq!(wake["previous_response_id"], "resp_final");
    assert!(wake["tools"] == after["tools"]);
    assert!(wake["instructions"] == after["instructions"]);
}

#[ignore = "the dsb backend: reworked in Task 9"]
#[tokio::test]
async fn carried_notification_precedes_binding_after_compaction_and_restart() {
    let mut bind = browser(3);
    bind[3]["response"]["usage"]["input_tokens"] = json!(125000);
    bind[3]["response"]["usage"]["total_tokens"] = json!(125007);
    let session = Session::new(vec![
        background_job(),
        mock::answer(),
        bind,
        compact(),
        mock::answer(),
        mock::answer(),
    ])
    .await;
    assert_eq!(session.run("http", false, "Run the job").await, 2);
    let binding = session.binding(1);
    assert_eq!(session.run("http", true, "Continue").await, 1);
    let log = session.server.log.lock().unwrap();
    assert_eq!(log.sends.len(), 6);
    let live = log.sends[4].body["input"].as_array().unwrap();
    let resumed = log.sends[5].body["input"].as_array().unwrap();
    let position = |needle: &str| {
        live.iter()
            .position(|v| v.to_string().contains(needle))
            .unwrap()
    };
    assert!(position("fixture-context") < position("<task-notification>"));
    assert!(position("<task-notification>") < position(&binding));
    assert!(
        resumed.starts_with(live),
        "post-cut prefix changed on resume"
    );
}

#[ignore = "the dsb backend: reworked in Task 9"]
#[tokio::test]
async fn offline_default_stays_loadable_when_the_backend_comes_online() {
    let mut session = Session::new(vec![
        mock::answer(),
        call(0, "ToolLoad", json!({"names":["Browser"]})),
        browser(1),
        mock::answer(),
    ])
    .await;
    let online = std::mem::replace(&mut session.endpoint, "http://127.0.0.1:1".into());
    session.run("http", false, "Start offline").await;
    session.endpoint = online;
    session
        .run("http", true, "Load Browser and check the title")
        .await;
    session.binding(1);
    let log = session.server.log.lock().unwrap();
    assert_eq!(log.sends.len(), 4);
    assert!(log.sends[0].body["tools"] == log.sends[1].body["tools"]);
    assert!(!log.sends[1].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "Browser"));
    assert!(log.sends[2].body["input"]
        .to_string()
        .contains("Task binding: unbound"));
}

#[ignore = "the dsb backend: reworked in Task 9"]
#[tokio::test]
async fn binding_and_deep_rule_survive_restart_and_native_compaction() {
    let session = Session::new(vec![
        browser(0),
        mock::answer(),
        browser(1),
        mock::answer(),
        compact(),
        browser(2),
        mock::answer(),
    ])
    .await;
    session
        .run("http", false, "Which format should I use?")
        .await;
    session.run("http", true, "Read the title again.").await;
    session.run("http", true, "/compact").await;
    session.run("http", true, "Check again.").await;
    let binding = session.binding(3);
    let log = session.server.log.lock().unwrap();
    assert_eq!(log.sends.len(), 7);
    let initial = &log.sends[0].body;
    let input = initial["input"].as_array().unwrap();
    let task = "Which format should I use?";
    let greeting = "Hi! How can I help you?";
    assert_eq!(input[0]["role"], "developer");
    assert_eq!(input[1]["role"], "user");
    assert!(input[1].to_string().contains("# Working environment"));
    assert!(!input[1].to_string().contains(task));
    assert_eq!(input[2]["role"], "assistant");
    assert_eq!(input[2]["content"][0]["text"], greeting);
    assert_eq!(input[3]["role"], "user");
    assert!(input[3].to_string().contains(task));
    for i in [0, 1, 2, 3, 5, 6] {
        let rows = &log.sends[i].body["input"];
        assert_deep_policy(rows);
        assert!(rows.as_array().unwrap().starts_with(&input[..3]), "prefix changed at {i}");
        assert_eq!(rows.to_string().matches(greeting).count(), 1);
        assert_eq!(rows.to_string().contains(task), i < 4);
    }
    let compact = log.sends[4].body.to_string();
    assert!(compact.contains(task));
    for marker in [
        greeting,
        "# Working environment",
        "# Execution Policy",
        "You are in deep reasoning mode.",
    ] {
        assert!(!compact.contains(marker));
    }
    let compacted = &log.sends[5].body;
    assert!(compacted["input"].to_string().contains("fixture-context"));
    // The result of the first turn still shows the binding; a compaction cut it.
    for (i, reminded) in [(2, false), (5, true)] {
        let request = &log.sends[i].body;
        assert!(request["tools"] == initial["tools"]);
        assert!(request["input"].to_string().contains(&binding), "missing binding on restart {i}");
        let last = request["input"].as_array().unwrap().last().unwrap().to_string();
        assert_eq!(last.contains(&binding), reminded, "restart {i}");
    }
}
