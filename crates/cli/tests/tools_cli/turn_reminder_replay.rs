//! Host reminders sent during a turn stay in the history the next turn sends.
//! The first request of a resumed turn must repeat the last request of the
//! previous turn as its prefix; a reminder that disappears on rebuild would
//! change that prefix and miss the provider's prompt cache from that point.
use axum::{extract::State, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

/// The scripted model: two Bash calls in one reply (which earns a Bash
/// reminder), then plain text; every later turn answers with plain text.
struct Fixture {
    format: &'static str,
    requests: Mutex<Vec<Value>>,
}

fn openai_stream(calls: &[(&str, &str)], text: &str) -> String {
    let (delta, finish) = if calls.is_empty() {
        (json!({"content": text}), "stop")
    } else {
        let calls: Vec<_> = calls
            .iter()
            .enumerate()
            .map(|(index, (id, command))| json!({"index":index,"id":id,"type":"function","function":{"name":"Bash","arguments":json!({"command":command}).to_string()}}))
            .collect();
        (json!({"tool_calls": calls}), "tool_calls")
    };
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]})
    )
}

fn anthropic_stream(calls: &[(&str, &str)], text: &str) -> String {
    let mut events = vec![
        json!({"type":"message_start","message":{"id":"m","model":"fixture","usage":{"input_tokens":1}}}),
    ];
    for (index, (id, command)) in calls.iter().enumerate() {
        events.extend([
            json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":id,"name":"Bash","input":{}}}),
            json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":json!({"command":command}).to_string()}}),
            json!({"type":"content_block_stop","index":index}),
        ]);
    }
    if calls.is_empty() {
        events.extend([
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
            json!({"type":"content_block_stop","index":0}),
        ]);
    }
    events.extend([
        json!({"type":"message_delta","delta":{"stop_reason":if calls.is_empty(){"end_turn"}else{"tool_use"}},"usage":{"output_tokens":1}}),
        json!({"type":"message_stop"}),
    ]);
    events
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

async fn respond(
    State(state): State<Arc<Fixture>>,
    Json(body): Json<Value>,
) -> impl axum::response::IntoResponse {
    let deployment = body["messages"].to_string().contains("deploy fixture");
    let write = body["messages"].to_string().contains("write fixture");
    let index = {
        let mut requests = state.requests.lock().unwrap();
        requests.push(body);
        requests.len() - 1
    };
    let calls: &[(&str, &str)] = if index == 0 && write {
        &[("fixture-write", "dc-write receipt.txt --content one")]
    } else if index == 0 && deployment {
        &[(
            "fixture-install",
            "true || ssh fixture 'opkg install fixture'",
        )]
    } else if index == 0 {
        &[
            ("replay-call-0", "printf a > out.txt"),
            ("replay-call-1", "cat file.txt"),
        ]
    } else {
        &[]
    };
    let text = format!("Reply {index}");
    let body = if state.format == "openai" {
        openai_stream(calls, &text)
    } else {
        anthropic_stream(calls, &text)
    };
    ([("content-type", "text/event-stream")], body)
}

struct Env {
    _temp: tempfile::TempDir,
    workspace: PathBuf,
    data: PathBuf,
    endpoint: String,
    fixture: Arc<Fixture>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn start(format: &'static str) -> Env {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let data = temp.path().join("data");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(workspace.join("file.txt"), "fixture\n").unwrap();
    let fixture = Arc::new(Fixture {
        format,
        requests: Mutex::new(Vec::new()),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let route = if format == "openai" {
        "/v1/chat/completions"
    } else {
        "/v1/messages"
    };
    let app = Router::new()
        .route(route, post(respond))
        .with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Env {
        _temp: temp,
        workspace,
        data,
        endpoint,
        fixture,
        server,
    }
}

async fn run(env: &Env, prompt: &str, extra: &[&str]) -> std::process::Output {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
    command
        .current_dir(&env.workspace)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .args([
            "--data-dir",
            env.data.to_str().unwrap(),
            "--base-url",
            &env.endpoint,
            "--api-format",
            env.fixture.format,
            "--api-key-env",
            "TURN_REMINDER_FIXTURE_KEY",
            "--model",
            "fixture",
            "--print",
            "--output-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "bypass",
            "--no-interactive",
        ])
        .args(extra)
        .args(["--", prompt])
        .env("TURN_REMINDER_FIXTURE_KEY", "fixture-only")
        .env("NO_PROXY", "127.0.0.1");
    for (key, _) in std::env::vars() {
        if key.starts_with("DEEPSEEK_CODE") {
            command.env_remove(key);
        }
    }
    let output = tokio::time::timeout(Duration::from_secs(90), command.output())
        .await
        .expect("the CLI did not exit within 90s")
        .expect("spawning the CLI");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn session_id(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|event| event["session_id"].as_str().map(str::to_owned))
        .expect("a session id in the stream")
}

fn history(format: &str, body: &Value) -> Vec<Value> {
    let mut rows: Vec<Value> = body["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        // Anthropic carries the system prompt outside the messages.
        .filter(|message| format == "anthropic" || message["role"] != "system")
        .collect();
    // Anthropic moves its cache breakpoint to the newest message; the marker
    // is not part of the cached content.
    for row in &mut rows {
        for block in row["content"].as_array_mut().into_iter().flatten() {
            if let Some(fields) = block.as_object_mut() {
                fields.remove("cache_control");
            }
        }
    }
    rows
}

fn mentions_reminder(rows: &[Value]) -> bool {
    rows.iter().any(|row| {
        row.to_string()
            .contains("split shell work across several Bash calls")
    })
}

#[tokio::test]
async fn post_answer_reminder_stays_between_replies_after_resume() {
    for format in ["openai", "anthropic"] {
        let env = start(format).await;
        let first = run(&env, "deploy fixture", &[]).await;
        let session = session_id(&first);
        run(&env, "Follow up", &["--resume", &session]).await;
        let requests = env.fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 4, "{format}");
        let sent = history(format, &requests[2]);
        let next = history(format, &requests[3]);
        let n = sent.len();
        assert!(sent[n - 2].to_string().contains("Reply 1"));
        assert!(sent[n - 1]
            .to_string()
            .contains("no deployment record was updated"));
        assert!(next.len() > n, "{format}");
        for (index, row) in sent.iter().enumerate() {
            assert_eq!(row, &next[index], "{format} changed prefix at {index}");
        }
        assert!(next[n].to_string().contains("Reply 2"));
        assert!(!next[n].to_string().contains("Reply 1"));
    }
}

#[tokio::test]
async fn write_receipt_stays_with_its_tool_batch_on_resume() {
    for format in ["openai", "anthropic"] {
        let env = start(format).await;
        let first = run(&env, "write fixture", &[]).await;
        run(&env, "Follow up", &["--resume", &session_id(&first)]).await;
        let requests = env.fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 3, "{format}");
        let sent = history(format, &requests[1]);
        let next = history(format, &requests[2]);
        let receipt = sent.last().unwrap().to_string();
        assert!(receipt.contains("Direct file writes") && receipt.contains("receipt.txt"));
        assert!(next.starts_with(&sent), "{format}: write receipt moved");
        assert!(next[sent.len()..]
            .iter()
            .all(|row| !row.to_string().contains("Direct file writes")));
    }
}

#[tokio::test]
async fn the_next_turn_repeats_reminders_sent_after_tool_results() {
    for format in ["openai", "anthropic"] {
        let env = start(format).await;
        let first = run(&env, "List the files", &[]).await;
        let session = session_id(&first);
        let turn_one = env.fixture.requests.lock().unwrap().len();
        assert_eq!(turn_one, 2, "{format}: one tool batch and the final answer");
        run(&env, "And now?", &["--resume", &session]).await;

        let requests = env.fixture.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 3, "{format}");
        let sent = history(format, &requests[1]);
        let next = history(format, &requests[2]);
        assert!(
            mentions_reminder(&sent),
            "{format}: two Bash calls in one reply earn a reminder: {sent:#?}"
        );
        // The previous request's rows come back unchanged and in place.
        assert!(next.len() > sent.len(), "{format}");
        if let Some(index) = (0..sent.len()).find(|&index| next[index] != sent[index]) {
            panic!(
                "{format}: the resumed request changes row {index} of {}:\nbefore: {}\nafter:  {}",
                sent.len(),
                sent[index],
                next[index]
            );
        }
        assert!(mentions_reminder(&next), "{format}: {next:#?}");
    }
}
