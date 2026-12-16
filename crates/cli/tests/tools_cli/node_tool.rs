//! Exercise the real CLI and host Node.js, with a loopback model only.
use axum::{extract::State, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

const CODE: &str = "console.log(process.release.name, 6 * 7); console.error('diagnostic', 9 * 9);";
const REMINDER: &str = r#"<system-reminder>
Prefer the dedicated `Node` tool for standalone Node.js snippets run with `node -e`, `node -p`, or a Bash heredoc. Use `console.log` to print a value and `cwd` to select a working directory. If `Node` is on-demand, load it first with `ToolLoad({"names":["Node"]})`.
</system-reminder>"#;

#[derive(Clone, Copy)]
enum Protocol {
    Chat,
    Responses,
    Anthropic,
}
use Protocol::*;

struct Mock {
    protocol: Protocol,
    calls: [(&'static str, Value); 2],
    requests: Mutex<Vec<Value>>,
}

async fn respond(
    State(mock): State<Arc<Mock>>,
    Json(body): Json<Value>,
) -> impl axum::response::IntoResponse {
    // A title request is not a step of the tool loop.
    let step = if body["stream"] != true || body.to_string().contains("Name the topic") {
        mock.calls.len()
    } else {
        let mut requests = mock.requests.lock().unwrap();
        requests.push(body);
        requests.len() - 1
    };
    let call = mock.calls.get(step);
    let id = format!("node-{step}");
    let events = match mock.protocol {
        Chat => {
            let delta = match call {
                Some((name, input)) => {
                    json!({"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":input.to_string()}}]})
                }
                None => json!({"content":"verified"}),
            };
            vec![
                json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":if call.is_some(){"tool_calls"}else{"stop"}}]}),
            ]
        }
        Responses => {
            let (delta, item) = if let Some((name, input)) = call {
                let item = json!({"type":"function_call","id":format!("fc-{id}"),"call_id":id,"name":name,"arguments":input.to_string()});
                (
                    json!({"type":"response.output_item.done","item":item}),
                    item,
                )
            } else {
                (
                    json!({"type":"response.output_text.delta","delta":"verified"}),
                    json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"verified"}]}),
                )
            };
            vec![
                delta,
                json!({"type":"response.completed","response":{"id":id,"model":"gpt-5.4","status":"completed","output":[item],"usage":{"input_tokens":20,"output_tokens":10,"total_tokens":30}}}),
            ]
        }
        Anthropic => {
            let (block, delta) = match call {
                Some((name, input)) => (
                    json!({"type":"tool_use","id":id,"name":name,"input":{}}),
                    json!({"type":"input_json_delta","partial_json":input.to_string()}),
                ),
                None => (
                    json!({"type":"text","text":""}),
                    json!({"type":"text_delta","text":"verified"}),
                ),
            };
            vec![
                json!({"type":"message_start","message":{"id":id,"type":"message","role":"assistant","model":"fixture","content":[],"usage":{"input_tokens":10,"output_tokens":0}}}),
                json!({"type":"content_block_start","index":0,"content_block":block}),
                json!({"type":"content_block_delta","index":0,"delta":delta}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":if call.is_some(){"tool_use"}else{"end_turn"}},"usage":{"output_tokens":10}}),
                json!({"type":"message_stop"}),
            ]
        }
    };
    let mut stream = String::new();
    for event in events {
        if let Some(kind) = event["type"].as_str() {
            stream.push_str(&format!("event: {kind}\n"));
        }
        stream.push_str(&format!("data: {event}\n\n"));
    }
    if matches!(mock.protocol, Chat) {
        stream.push_str("data: [DONE]\n\n");
    }
    ([("content-type", "text/event-stream")], stream)
}

async fn run(
    protocol: Protocol,
    binary: &Path,
    workspace: &Path,
    calls: [(&'static str, Value); 2],
) -> Vec<Value> {
    let mock = Arc::new(Mock {
        protocol,
        calls,
        requests: Mutex::default(),
    });
    let route = match protocol {
        Chat => "/v1/chat/completions",
        Responses => "/v1/responses",
        Anthropic => "/v1/messages",
    };
    let app = Router::new()
        .route(route, post(respond))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let data = tempfile::tempdir().unwrap();
    let mut command = tokio::process::Command::new(binary);
    command
        .current_dir(workspace)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .arg("--data-dir")
        .arg(data.path())
        .env("NO_PROXY", "127.0.0.1");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("DEEPSEEK_CODE") {
            command.env_remove(key);
        }
    }
    if matches!(protocol, Responses) {
        // CLI base-url overrides clear the built-in id required by Responses.
        let mut config = deepseek_code_core::config::AppConfig::default();
        config.providers.push(
            serde_json::from_value(json!({
                "id":"fixture","name":"fixture","provider_type":"openai","api_key":"local-only",
                "base_url":url,"enabled":true,"is_default":true,"settings":{"builtinId":"openai"},
                "supports_web_search":false,
                "models":[{"id":"gpt-5.4","name":"gpt-5.4","enabled":true,"api":"openai-responses",
                    "context_window":128000,"max_tokens":4096,"supports_vision":false,
                    "supports_tools":true,"supports_text":true,"supports_streaming":true}]
            }))
            .unwrap(),
        );
        deepseek_code_core::data_layout::write_config_file(
            data.path().join("config/config.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        command.args(["--model", "fixture::gpt-5.4"]);
    } else {
        let api = if matches!(protocol, Chat) {
            "openai"
        } else {
            "anthropic"
        };
        command
            .args([
                "--base-url",
                &url,
                "--api-format",
                api,
                "--model",
                "fixture",
                "--api-key-env",
                "NODE_FIXTURE_KEY",
            ])
            .env("NODE_FIXTURE_KEY", "local-only");
    }
    command.args([
        "--print",
        "--no-interactive",
        "--permission-mode",
        "ask",
        "--allowed-tools",
        "Bash",
        "Node",
        "--",
        "Verify the fixture",
    ]);
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("CLI timeout")
        .unwrap();
    server.abort();
    let requests = std::mem::take(&mut *mock.requests.lock().unwrap());
    if let Some(dir) = std::env::var_os("DCL_NODE_TEST_EVIDENCE_DIR") {
        let dir = PathBuf::from(dir);
        fs::create_dir_all(&dir).unwrap();
        let name = std::thread::current().name().unwrap().replace(':', "_");
        fs::write(
            dir.join(format!("{name}.json")),
            serde_json::to_vec_pretty(&requests).unwrap(),
        )
        .unwrap();
    }
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        requests.len(),
        3,
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    requests
}

fn messages(protocol: Protocol, body: &Value) -> &[Value] {
    body[if matches!(protocol, Responses) {
        "input"
    } else {
        "messages"
    }]
    .as_array()
    .unwrap()
}

/// Match the last call and its adjacent result using the IDs actually replayed on the wire.
fn result<'a>(protocol: Protocol, body: &'a Value, name: &str) -> (&'a str, &'a [Value]) {
    let items = messages(protocol, body);
    let index = items
        .iter()
        .rposition(|item| match protocol {
            Chat => item["tool_calls"][0]["function"]["name"] == name,
            Responses => item["type"] == "function_call" && item["name"] == name,
            Anthropic => item["role"] == "assistant" && item["content"][0]["name"] == name,
        })
        .expect("missing tool call");
    let call = &items[index];
    let reply = &items[index + 1];
    let rest = &items[index + 2..];
    match protocol {
        Chat => {
            assert_eq!(reply["role"], "tool");
            assert_eq!(reply["tool_call_id"], call["tool_calls"][0]["id"]);
            (reply["content"].as_str().unwrap(), rest)
        }
        Responses => {
            assert_eq!(reply["type"], "function_call_output");
            assert_eq!(reply["call_id"], call["call_id"]);
            (reply["output"].as_str().unwrap(), rest)
        }
        Anthropic => {
            assert_eq!(reply["role"], "user");
            let blocks = reply["content"].as_array().unwrap();
            assert_eq!(blocks[0]["type"], "tool_result");
            assert_eq!(blocks[0]["tool_use_id"], call["content"][0]["id"]);
            (blocks[0]["content"].as_str().unwrap(), &blocks[1..])
        }
    }
}

async fn execute(protocol: Protocol, binary: &Path) {
    let workspace = tempfile::tempdir().unwrap();
    let requests = run(
        protocol,
        binary,
        workspace.path(),
        [
            ("ToolLoad", json!({"names":["Node"]})),
            ("Node", json!({"code":CODE,"save_name":"probe.cjs"})),
        ],
    )
    .await;
    let first = &requests[0];
    assert!(messages(protocol, first)
        .iter()
        .any(|m| m["role"] == "user" && m["content"].to_string().contains("- Node: ")));
    let has = |request: &Value, name: &str| {
        request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == name || t["function"]["name"] == name)
    };
    assert!(has(first, "ToolLoad"));
    assert!(!has(first, "Node"));
    let loaded = &requests[1];
    let (load, rest) = result(protocol, loaded, "ToolLoad");
    assert!(load.starts_with("Loaded Node."), "{load}");
    let tools = if matches!(protocol, Responses) {
        assert!(!has(loaded, "Node"));
        assert_eq!(rest[0]["type"], "tool_search_call");
        assert_eq!(rest[1]["type"], "tool_search_output");
        assert_eq!(rest[0]["call_id"], rest[1]["call_id"]);
        &rest[1]["tools"]
    } else {
        &loaded["tools"]
    };
    let node = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.get("function").unwrap_or(t))
        .find(|t| t["name"] == "Node")
        .unwrap();
    let schema = node.get("parameters").unwrap_or(&node["input_schema"]);
    let expected = deepseek_code_core::tools::get_tool_definitions()
        .into_iter()
        .find(|t| t.name == "Node")
        .unwrap();
    assert_eq!(schema, &expected.input_schema);
    assert_eq!(schema["required"], json!(["code"]));
    assert_eq!(schema["properties"].as_object().unwrap().len(), 8);
    let (text, _) = result(protocol, &requests[2], "Node");
    assert!(
        text.contains("stdout:\nnode 42") && text.contains("stderr:\ndiagnostic 81"),
        "{text}"
    );
    let file = workspace.path().join("temp/probe.cjs");
    assert_eq!(fs::read_to_string(&file).unwrap(), CODE);
    let path = file.canonicalize().unwrap();
    assert!(
        text.contains(&format!(
            "script: {}",
            path.to_string_lossy().trim_start_matches(r"\\?\")
        )),
        "{text}"
    );
}

async fn coach(protocol: Protocol) {
    let workspace = tempfile::tempdir().unwrap();
    let requests = run(
        protocol,
        Path::new(env!("CARGO_BIN_EXE_dcl")),
        workspace.path(),
        [
            ("Bash", json!({"command":"node -e 'console.log(6 * 7)'"})),
            ("Bash", json!({"command":"node -p '9 * 9'"})),
        ],
    )
    .await;
    for (i, body) in requests.iter().enumerate() {
        assert_eq!(
            body.to_string()
                .matches("Prefer the dedicated `Node` tool")
                .count(),
            usize::from(i == 2)
        );
    }
    let (first, _) = result(protocol, &requests[1], "Bash");
    let (second, rest) = result(protocol, &requests[2], "Bash");
    assert!(first.lines().any(|l| l == "42"), "{first}");
    assert!(second.lines().any(|l| l == "81"), "{second}");
    if matches!(protocol, Anthropic) {
        assert_eq!(rest[0]["type"], "text");
        assert_eq!(rest[0]["text"], REMINDER);
    } else {
        assert_eq!(rest[0]["role"], "user");
        let content = &rest[0]["content"];
        if matches!(protocol, Responses) {
            assert_eq!(content[0]["type"], "input_text");
            assert_eq!(content[0]["text"], REMINDER);
        } else {
            assert_eq!(content, REMINDER);
        }
    }
}

#[tokio::test]
async fn chat_completions_loads_executes_and_renders() {
    execute(Chat, Path::new(env!("CARGO_BIN_EXE_dcl"))).await;
}

#[tokio::test]
async fn responses_loads_executes_and_renders() {
    execute(Responses, Path::new(env!("CARGO_BIN_EXE_dcl"))).await;
}

#[tokio::test]
async fn anthropic_loads_executes_and_renders() {
    execute(Anthropic, Path::new(env!("CARGO_BIN_EXE_dcl"))).await;
}

#[tokio::test]
async fn chat_completions_coaching_follows_tool_results() {
    coach(Chat).await;
}

#[tokio::test]
async fn responses_coaching_follows_tool_results() {
    coach(Responses).await;
}

#[tokio::test]
async fn anthropic_coaching_follows_tool_results() {
    coach(Anthropic).await;
}

#[tokio::test]
async fn installed_binary_smoke() {
    let binary = std::env::var_os("DCL_NODE_TEST_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_dcl").into());
    assert!(
        binary.is_absolute(),
        "DCL_NODE_TEST_BINARY must be absolute"
    );
    execute(Chat, &binary).await;
}
