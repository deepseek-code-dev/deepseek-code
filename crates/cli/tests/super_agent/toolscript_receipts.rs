//! Files written inside a ToolScript reach the turn that ran it, and private
//! links stay out of the script's log and nested history.
#![cfg(unix)]

#[path = "../../../runtime/tests/support/session_sql.rs"]
mod fixture_sql;
use axum::{extract::State, response::IntoResponse, routing::post, Json, Router};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const LINK: &str =
    "vless://00000000-0000-4000-8000-000000000000@example.invalid:443?type=tcp#fixture";
// The script fails after its write, which must still be reported.
const SOURCE: &str = r#"
await tools.call("Write", {file_path: "nested.txt", content: args.link});
await tools.call("Read", {file_path: "nested.txt"});
throw new Error("after the write");
"#;

type Requests = Arc<Mutex<Vec<Value>>>;

async fn respond(State(requests): State<Requests>, Json(body): Json<Value>) -> impl IntoResponse {
    let index = {
        let mut requests = requests.lock().unwrap();
        requests.push(body);
        requests.len()
    };
    let frames = if index == 1 {
        let input = json!({"source": SOURCE, "args": {"link": LINK}}).to_string();
        [
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call","type":"function","function":{"name":"ToolScript","arguments":input}}]},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
        ]
    } else {
        [
            json!({"choices":[{"index":0,"delta":{"content":"done"},"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
        ]
    };
    let mut stream: String = frames.iter().map(|f| format!("data: {f}\n\n")).collect();
    stream.push_str("data: [DONE]\n\n");
    ([("content-type", "text/event-stream")], stream)
}

#[tokio::test]
async fn nested_writes_reach_the_turn_and_private_links_stay_out_of_records() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let work = root.path().join("work");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let requests = Requests::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(respond))
        .with_state(requests.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/providers.json"),
        json!([{
            "id":"fixture", "name":"Fixture", "base_url":base, "api_key":"fixture-only",
            "api_format":"openai", "enabled":true,
            "models":[{"id":"fixture-model", "name":"Fixture", "enabled":true,
                "context_window":128000,"max_tokens":4096,"supports_web_search":false,"supports_vision":false}]
        }])
        .to_string(),
    )
    .unwrap();
    use deepseek_code_core::services::customization::{self, ToolLoading};
    let mut settings = customization::load(&data).unwrap();
    let resident = ToolLoading {
        enabled: true,
        on_demand: false,
    };
    settings.tool_loading.insert("ToolScript".into(), resident);
    customization::save(&data, &settings, &[]).unwrap();
    let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
    cmd.args(["--print", "--data-dir"])
        .arg(&data)
        .arg("--path")
        .arg(&work)
        .args(["--provider", "fixture", "--model", "fixture-model"])
        .args([
            "--permission-mode",
            "bypassPermissions",
            "--session-id",
            &session,
            "fixture task",
        ])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for (key, _) in std::env::vars() {
        if key.starts_with("DEEPSEEK_CODE") {
            cmd.env_remove(key);
        }
    }
    let output = tokio::time::timeout(Duration::from_secs(90), cmd.output())
        .await
        .unwrap()
        .unwrap();
    server.abort();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(work.join("nested.txt")).unwrap(),
        LINK
    );

    let requests = requests.lock().unwrap();
    let last = requests[1]["messages"].to_string();
    assert!(last.contains("after the write"), "{last}");
    let receipt = last
        .split("Direct file writes this turn")
        .nth(1)
        .expect(&last);
    assert!(
        receipt.split(']').next().unwrap().contains("nested.txt"),
        "{last}"
    );

    let jobs = data.join("tasks/toolscript-jobs");
    let mode = |path: &std::path::Path| path.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&jobs), 0o700);
    let job = std::fs::read_dir(&jobs)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    for name in ["output.log", "files.jsonl"] {
        assert_eq!(mode(&job.join(name)), 0o600, "{name}");
        assert!(!std::fs::read_to_string(job.join(name))
            .unwrap()
            .contains("vless://"));
    }
    let log = std::fs::read_to_string(job.join("output.log")).unwrap();
    assert!(
        log.contains("[REDACTED]") && log.contains("nested.txt"),
        "{log}"
    );

    let conn = fixture_sql::shard_connection(&data, &session).unwrap();
    let rows: Vec<(String, String, Option<String>)> = conn
        .prepare(
            "SELECT t.name, COALESCE(t.input,'')||COALESCE(t.output,''), o.parent_tool_call_id
             FROM deepseek_code_tool_calls t
             LEFT JOIN deepseek_code_tool_call_origins o ON o.tool_call_id=t.id",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 3);
    for (name, text, parent) in rows {
        // The top-level call is replayed to the model and stays as it was sent.
        assert_eq!(text.contains(LINK), parent.is_none(), "{name}: {text}");
    }
}
