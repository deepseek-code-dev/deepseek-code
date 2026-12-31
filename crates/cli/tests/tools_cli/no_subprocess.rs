//! The no-subprocess switch in a real `dcl` process, with a loopback model only.
use axum::{extract::State, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

type Requests = Arc<Mutex<Vec<Value>>>;

/// Calls Bash, then Write, then ToolScript, then answers.
async fn respond(
    State(requests): State<Requests>,
    Json(body): Json<Value>,
) -> impl axum::response::IntoResponse {
    let step = if body["stream"] != true || body.to_string().contains("Name the topic") {
        usize::MAX
    } else {
        let mut requests = requests.lock().unwrap();
        requests.push(body);
        requests.len()
    };
    let call = match step {
        1 => Some((
            "Bash",
            json!({"command":"printf 'b\na\n' | sort > ran.txt; sed -i s/8080/9090/ server.yaml; git --version","description":"fixture"}),
        )),
        2 => Some((
            "Write",
            json!({"file_path":"note.txt","content":"written\n"}),
        )),
        3 => Some((
            "ToolScript",
            json!({"source":"const text = await tools.call('Read', {file_path:'note.txt'}); return {read: text.includes('written'), sum: 6 * 7};"}),
        )),
        _ => None,
    };
    let delta = match &call {
        Some((name, input)) => {
            json!({"tool_calls":[{"index":0,"id":format!("call-{step}"),"type":"function","function":{"name":name,"arguments":input.to_string()}}]})
        }
        None => json!({"content":"done"}),
    };
    let finish = if call.is_some() { "tool_calls" } else { "stop" };
    let stream = [
        json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect::<String>()
        + "data: [DONE]\n\n";
    ([("content-type", "text/event-stream")], stream)
}

fn dcl(data: &Path, workspace: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("DEEPSEEK_CODE") {
            command.env_remove(key);
        }
    }
    command
        .current_dir(workspace)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .env("NO_PROXY", "127.0.0.1")
        .arg("--data-dir")
        .arg(data);
    command
}

async fn run(command: &mut tokio::process::Command) -> String {
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("CLI timeout")
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout)
}

fn tool_names(request: &Value) -> Vec<&str> {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect()
}

async fn turn(data: &Path, workspace: &Path) -> Vec<Value> {
    let requests = Requests::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(respond))
        .with_state(requests.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut command = dcl(data, workspace);
    command.env("FIXTURE_KEY", "local-only").args([
        "--base-url",
        &url,
        "--api-format",
        "openai",
        "--model",
        "fixture",
        "--api-key-env",
        "FIXTURE_KEY",
        "--print",
        "--yolo",
        "Write the note",
    ]);
    run(&mut command).await;
    server.abort();
    let requests = requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 4);
    requests
}

#[tokio::test]
async fn the_saved_switch_hides_programs_and_keeps_file_tools() {
    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    // Starting this server would leave a file behind.
    let mcp = json!({"mcpServers":{"local":{"command":"sh","args":["-c","echo ran > mcp.txt"]}}});
    fs::write(data.path().join("mcp-servers.json"), mcp.to_string()).unwrap();
    run(dcl(data.path(), workspace.path()).args(["config", "set", "no_subprocess", "true"])).await;
    let shown = run(dcl(data.path(), workspace.path()).args(["config", "show"])).await;
    assert!(shown.contains("\"no_subprocess\": true"), "{shown}");

    let server = "{\"listen\": 8080, \"password\": \"FIXTURE_PASSWORD\"}\n";
    fs::write(workspace.path().join("server.yaml"), server).unwrap();

    let requests = turn(data.path(), workspace.path()).await;
    // The diff of a changed file reaches the model without its credentials.
    let result = requests[1]["messages"].to_string();
    assert!(result.contains("9090") && result.contains("[REDACTED]"), "{result}");
    assert!(!result.contains("FIXTURE_PASSWORD"), "{result}");
    let names = tool_names(&requests[0]);
    assert!(
        names.contains(&"Read") && names.contains(&"Write") && names.contains(&"Bash"),
        "{names:?}"
    );
    let programs = ["PowerShell", "Python", "Node", "GitHub", "Monitor", "LSP"];
    for name in programs {
        assert!(!names.contains(&name), "{names:?}");
    }
    let first = requests[0]["messages"].to_string();
    assert!(first.contains("Programs: none can be started"), "{first}");
    let bash = requests[0]["tools"].to_string();
    assert!(bash.contains("No program can be started on this device") && bash.contains("`sort`"));
    assert!(!first.contains(" - Shell: ") && !first.contains(" - Node.js version: "));
    // The list of loadable tools names each one at the start of a line.
    for name in programs {
        assert!(!first.contains(&format!("\\n- {name}:")), "{name}: {first}");
    }
    let refused = requests[1]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(
        refused.contains("Starting programs is turned off"),
        "{refused}"
    );
    // The built-in shell and its commands need no program.
    assert_eq!(
        fs::read_to_string(workspace.path().join("ran.txt")).unwrap(),
        "a\nb\n"
    );
    // ToolScript runs in this process, and its own calls still work.
    let messages = requests[3]["messages"].as_array().unwrap();
    let script: Value =
        serde_json::from_str(messages.last().unwrap()["content"].as_str().unwrap()).unwrap();
    assert_eq!(script, json!({"read":true,"sum":42}));
    assert!(!workspace.path().join("mcp.txt").exists());
    assert_eq!(
        fs::read_to_string(workspace.path().join("note.txt")).unwrap(),
        "written\n"
    );
}

#[tokio::test]
async fn programs_run_when_the_switch_is_off() {
    let data = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let requests = turn(data.path(), workspace.path()).await;
    assert!(tool_names(&requests[0]).contains(&"Bash"));
    assert!(!requests[0]["messages"]
        .to_string()
        .contains("Programs: none"));
    assert!(workspace.path().join("ran.txt").exists());
}
