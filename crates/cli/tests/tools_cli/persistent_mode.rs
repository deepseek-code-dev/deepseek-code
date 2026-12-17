//! `/persistent` reaches the model once per change, not with every request.
use axum::{extract::State, http::header::CONTENT_TYPE, routing::post, Json, Router};
use deepseek_code_core::db::session_store::settings::PERSISTENT_MODE;
use deepseek_code_core::runtime::{RuntimePaths, SessionStore};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

async fn respond(
    State(requests): State<Arc<Mutex<Vec<Value>>>>,
    Json(body): Json<Value>,
) -> impl axum::response::IntoResponse {
    requests.lock().unwrap().push(body);
    let reply = json!({"choices":[{"index":0,"delta":{"content":"ok"},"finish_reason":"stop"}]});
    let body = format!("data: {reply}\n\ndata: [DONE]\n\n");
    ([(CONTENT_TYPE, "text/event-stream")], body)
}

#[tokio::test]
async fn persistent_mode_is_announced_once_for_each_change() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let data = temp.path().join("data");
    let paths = RuntimePaths::new(data.clone()).unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let id = store.create(&workspace, "fixture", "cli-runtime").unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/v1/chat/completions", post(respond))
        .with_state(requests.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    // (mode before the turn, instructions and removals in that turn's request)
    for (mode, on, off) in [
        (false, 0, 0),
        (true, 1, 0),
        (true, 1, 0),
        (false, 1, 1),
        (false, 1, 1),
    ] {
        store
            .db
            .open_session(&id)
            .unwrap()
            .write(|w| w.set_setting(PERSISTENT_MODE, &mode))
            .unwrap();
        requests.lock().unwrap().clear();
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
        command
            .current_dir(&workspace)
            .env("CLAUDE_CONFIG_DIR", temp.path().join("empty-user-config"))
            .env("PERSISTENT_FIXTURE_KEY", "fixture-not-secret")
            .arg("--data-dir")
            .arg(&data)
            .args(["--base-url", &endpoint, "--api-format", "openai"])
            .args([
                "--api-key-env",
                "PERSISTENT_FIXTURE_KEY",
                "--model",
                "fixture",
            ])
            .args(["--permission-mode", "bypass", "--resume", &id])
            .args(["--print", "--no-interactive", "go on"])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(60), command.output())
            .await
            .unwrap()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let requests = requests.lock().unwrap();
        let turn = requests
            .iter()
            .map(|request| request["messages"].to_string())
            .rfind(|messages| messages.contains("go on"))
            .expect("the turn reaches the model");
        let count = |text: &str| turn.matches(text).count();
        assert_eq!(
            count("Persistent mode is on for this session"),
            on,
            "{mode}: {turn}"
        );
        assert_eq!(count("Persistent mode is off."), off, "{mode}: {turn}");
    }
    server.abort();
}
