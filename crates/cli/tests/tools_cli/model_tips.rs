//! Host reminders for one model set, and for a deployment without a record.
use axum::{extract::State, http::header::CONTENT_TYPE, routing::post, Json, Router};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

type Requests = Arc<Mutex<Vec<Value>>>;

/// Runs `install` once when the user asks to deploy, then only answers.
async fn respond(
    State(requests): State<Requests>,
    Json(body): Json<Value>,
) -> impl axum::response::IntoResponse {
    let messages = body["messages"].as_array().unwrap();
    let called = messages.iter().any(|m| m["role"] == "tool");
    let deploy = !called && body["tools"].is_array() && body.to_string().contains("deploy it");
    let delta = if deploy {
        // `||` keeps the install from running; the text is what counts.
        let input = json!({"command": "true || ssh fixture 'opkg install openssh-server'", "description": "Install OpenSSH"});
        json!({"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"Bash","arguments":input.to_string()}}]})
    } else {
        json!({"content": "ok"})
    };
    let finish = if deploy { "tool_calls" } else { "stop" };
    requests.lock().unwrap().push(body);
    let reply = json!({"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
    let body = format!("data: {reply}\n\ndata: [DONE]\n\n");
    ([(CONTENT_TYPE, "text/event-stream")], body)
}

async fn dcl(root: &Path, args: &[&str]) -> String {
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
    command
        .current_dir(&workspace)
        .env("CLAUDE_CONFIG_DIR", root.join("empty-user-config"))
        .env("TIPS_FIXTURE_KEY", "fixture-not-secret")
        .arg("--data-dir")
        .arg(root.join("data"))
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(60), command.output())
        .await
        .unwrap()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[tokio::test]
async fn reminders_follow_the_model_set_and_unrecorded_deployments() {
    let temp = tempfile::tempdir().unwrap();
    let requests = Requests::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/v1/chat/completions", post(respond))
        .with_state(requests.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let ask = |model: &'static str, prompt: &'static str| {
        let (requests, endpoint, root) = (requests.clone(), endpoint.clone(), temp.path());
        async move {
            requests.lock().unwrap().clear();
            let args = [
                "--base-url",
                &endpoint,
                "--api-format",
                "openai",
                "--api-key-env",
                "TIPS_FIXTURE_KEY",
                "--model",
                model,
                "--permission-mode",
                "bypass",
                "--print",
                "--no-interactive",
                prompt,
            ];
            dcl(root, &args).await;
            let turn = requests
                .lock()
                .unwrap()
                .iter()
                .map(|request| request["messages"].to_string())
                .filter(|messages| {
                    messages.contains(prompt) && messages.contains("Working environment")
                })
                .collect::<Vec<_>>();
            turn
        }
    };
    let tips = |turn: &[String]| turn[0].matches("<model_tips>").count();

    assert_eq!(tips(&ask("deepseek-v4.1-flash", "say hi").await), 1);
    assert_eq!(tips(&ask("fixture", "say hi").await), 0);
    dcl(
        temp.path(),
        &["config", "set", "model_tips.models", "fixture"],
    )
    .await;
    assert_eq!(tips(&ask("fixture", "say hi").await), 1);
    assert_eq!(tips(&ask("deepseek-v4.1-flash", "say hi").await), 0);
    dcl(
        temp.path(),
        &["config", "set", "model_tips.enabled", "false"],
    )
    .await;
    assert_eq!(tips(&ask("fixture", "say hi").await), 0);

    let reminder = "no deployment record was updated";
    let turn = ask("fixture", "deploy it").await;
    let counts: Vec<_> = turn.iter().map(|m| m.matches(reminder).count()).collect();
    assert_eq!(counts, [0, 0, 1], "tool call, first answer, reminded once");
    assert!(turn[2].contains("(last: Install OpenSSH)"));
    dcl(
        temp.path(),
        &["config", "set", "memory.deploy_enabled", "false"],
    )
    .await;
    let turn = ask("fixture", "deploy it").await;
    assert_eq!(turn.len(), 2);
    assert!(!turn[1].contains(reminder));
    server.abort();
}
