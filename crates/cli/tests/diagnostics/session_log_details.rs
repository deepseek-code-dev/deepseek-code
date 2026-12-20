//! One real turn, checked in its request records and in its session database.
use axum::{response::IntoResponse, routing::get, routing::post, Json, Router};
use deepseek_code_core::{
    permissions::http_grants, runtime::RuntimePaths, services::customization,
};
use serde_json::{json, Value};
use std::process::Stdio;

/// Answers a page question and passes a prompt hook.
const SIDE: &str = r#"{"ok":true}"#;

async fn chat(Json(body): Json<Value>) -> axum::response::Response {
    let messages = body["messages"].as_array().unwrap();
    let tool = |name: &str| {
        body["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t["function"]["name"] == name))
    };
    let (delta, finish) = if messages.iter().any(|m| m["role"] == "tool") {
        (json!({"content":"LOG_CASE_DONE"}), "stop")
    } else if tool("WebFetch") {
        let prompt = body["messages"].to_string();
        let url: String = prompt
            .split("PAGE=")
            .nth(1)
            .unwrap()
            .chars()
            .take_while(|c| !c.is_whitespace())
            .collect();
        let calls = json!([
            {"index":0,"id":"call-shell","type":"function","function":{"name":"Bash","arguments":json!({"command":"printf shell-output; sleep 0.2","description":"Print"}).to_string()}},
            {"index":1,"id":"call-page","type":"function","function":{"name":"WebFetch","arguments":json!({"url":url,"prompt":"What is the title?"}).to_string()}}
        ]);
        (json!({"tool_calls":calls}), "tool_calls")
    } else {
        (json!({"content":SIDE}), "stop")
    };
    let usage = json!({"prompt_tokens":100,"completion_tokens":7,"total_tokens":107});
    if body["stream"] != true {
        return Json(json!({"id":"r","choices":[{"index":0,"message":{"role":"assistant","content":SIDE},"finish_reason":"stop"}],"usage":usage})).into_response();
    }
    let frames = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}],"usage":usage})
    );
    ([("content-type", "text/event-stream")], frames).into_response()
}

#[tokio::test]
async fn records_and_database_describe_the_same_turn() {
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .route(
            "/page",
            get(|| async { "Fixture title line.\n".repeat(3000) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let temp = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(temp.path().join("data")).unwrap();
    drop(paths.open_database().unwrap());
    deepseek_code_core::data_layout::write_config_file(
        paths.data_dir.join("config/providers.json"),
        json!([{
            "id":"fixture","name":"fixture","base_url":base,"api_key":"sk-test-only","api_format":"openai","enabled":true,
            "models":[{"id":"fixture-model","name":"fixture","enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false}]
        }])
        .to_string(),
    )
    .unwrap();
    deepseek_code_core::data_layout::write_config_file(
        paths.data_dir.join("config/settings.json"),
        json!({"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"prompt","prompt":"Check $ARGUMENTS","timeout":20}]}]}}).to_string(),
    )
    .unwrap();
    let mut config = customization::load(&paths.data_dir).unwrap();
    config.tool_loading.insert(
        "WebFetch".into(),
        customization::ToolLoading {
            enabled: true,
            on_demand: false,
        },
    );
    customization::save(&paths.data_dir, &config, &[]).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    http_grants::grant(
        &paths.data_dir,
        temp.path(),
        &id,
        &base,
        http_grants::GrantScope::User,
    )
    .unwrap();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
    for (key, _) in std::env::vars() {
        if key.starts_with("DEEPSEEK_CODE") {
            command.env_remove(key);
        }
    }
    let output = command
        .arg("--data-dir")
        .arg(&paths.data_dir)
        .arg("--path")
        .arg(temp.path())
        .args(["--print", "--yolo", "--provider", "fixture"])
        .args(["--model", "fixture-model", "--session-id", &id])
        .arg(format!("Read PAGE={base}/page now"))
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(std::time::Duration::from_secs(60), output)
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        text.contains("LOG_CASE_DONE"),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.abort();

    let db = rusqlite::Connection::open(
        paths
            .data_dir
            .join(format!("data/sessions/{id}/session.db")),
    )
    .unwrap();
    let rows = |sql: &str| -> Vec<Value> {
        let mut statement = db.prepare(sql).unwrap();
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap();
        rows.map(|row| serde_json::from_str(&row.unwrap()).unwrap())
            .collect()
    };
    let turns = rows("SELECT json_quote(id) FROM deepseek_code_execution_turns");
    assert_eq!(turns.len(), 1);

    // Every main request carries the stored turn's ID, in header and metadata.
    let records = paths.data_dir.join("diagnostics/request-records").join(&id);
    let mut main = 0;
    for entry in std::fs::read_dir(records).unwrap() {
        let path = entry.unwrap().path();
        let name = path.to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".meta.json") else {
            continue;
        };
        let read = |path: &str| -> Value {
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
        };
        let meta = read(&name);
        assert!(meta["duration_ms"].is_u64(), "{meta}");
        if meta["purpose"] != "main" {
            continue;
        }
        main += 1;
        assert_eq!(meta["turn_id"], turns[0]);
        assert!(read(&format!("{stem}.headers.json"))
            .to_string()
            .contains(turns[0].as_str().unwrap()));
        let events = meta["event_timing"]["events"].as_array().unwrap();
        assert!(!events.is_empty(), "{meta}");
    }
    assert_eq!(main, 2);

    // The page summary and the prompt hook are counted in the turn that ran them.
    let side = rows(
        "SELECT json_object('kind',json_extract(m.value,'$.kind'),'turn',json_extract(m.value,'$.turnId'),'number',r.request_number,'input',r.input_tokens,'output',r.output_tokens,'ms',r.total_duration_ms,'finish',r.finish_reason)
         FROM deepseek_code_model_requests r JOIN deepseek_code_request_metadata m ON m.request_id=r.id
         WHERE json_extract(m.value,'$.kind') IS NOT NULL",
    );
    for kind in ["web_fetch", "hook"] {
        let row = side.iter().find(|r| r["kind"] == kind);
        let row = row.unwrap_or_else(|| panic!("{kind}: {side:?}"));
        assert_eq!(row["turn"], turns[0]);
        assert_eq!(row["number"], Value::Null);
        assert_eq!((&row["input"], &row["output"]), (&json!(100), &json!(7)));
        assert!(row["ms"].is_u64() && row["finish"] == "stop", "{row}");
    }

    // Both tools have a start time inside the turn and a duration.
    let tools = rows(
        "SELECT json_object('name',c.name,'start',t.started_at_ms,'ms',t.duration_ms)
         FROM deepseek_code_tool_calls c JOIN deepseek_code_tool_call_timings t ON t.tool_call_id=c.id",
    );
    assert_eq!(tools.len(), 2, "{tools:?}");
    let now = chrono::Utc::now().timestamp_millis();
    for tool in &tools {
        let start = tool["start"].as_i64().unwrap();
        assert!(start > now - 60_000 && start <= now, "{tool}");
        if tool["name"] == "Bash" {
            assert!(tool["ms"].as_u64().unwrap() >= 200, "{tool}");
        }
    }
}
