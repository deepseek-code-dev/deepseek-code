// Host notices reach the model as their own reminder after the tool results,
// never inside a tool result, on both wire protocols: Bash coaching and the
// skill reminder that comes with loading `cua_js`.

use super::*;
use crate::permissions::PermissionMode;
use axum::{response::IntoResponse, routing::post, Json, Router};

/// Commands the scripted model runs, one per turn: a redundant `cd` first,
/// then read-only commands until the serial notice is due. The test binary
/// has no brush role, so they run in `bash`.
const COMMANDS: [&str; 3] = ["cd . && ls", "ls", "ls"];

fn stream(format: &str, index: usize) -> String {
    let call = COMMANDS.get(index).map(|command| {
        (
            format!("bash-{index}"),
            "Bash",
            json!({"command": command, "shell": "bash"}).to_string(),
        )
    });
    scripted(format, call)
}

/// One streamed model turn: a single tool call, or the final `COMPLETE` text.
fn scripted(format: &str, call: Option<(String, &str, String)>) -> String {
    let events = if format == "openai" {
        vec![match &call {
            Some((id, name, input)) => {
                json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":id,"type":"function","function":{"name":name,"arguments":input}}]},"finish_reason":"tool_calls"}]})
            }
            None => {
                json!({"choices":[{"index":0,"delta":{"content":"COMPLETE"},"finish_reason":"stop"}]})
            }
        }]
    } else {
        let mut events = vec![
            json!({"type":"message_start","message":{"id":"m","model":"fixture","usage":{"input_tokens":1}}}),
        ];
        match &call {
            Some((id, name, input)) => events.extend([
                json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":input}}),
                json!({"type":"content_block_stop","index":0}),
            ]),
            None => events.extend([
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"COMPLETE"}}),
                json!({"type":"content_block_stop","index":0}),
            ]),
        }
        events.extend([
            json!({"type":"message_delta","delta":{"stop_reason":if call.is_some(){"tool_use"}else{"end_turn"}},"usage":{"output_tokens":1}}),
            json!({"type":"message_stop"}),
        ]);
        events
    };
    let mut stream = events
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect::<String>();
    if format == "openai" {
        stream.push_str("data: [DONE]\n\n");
    }
    stream
}

/// The texts of the request's tool results and of the host messages that
/// follow them, in order.
fn tool_results_and_reminders(format: &str, body: &Value) -> (Vec<String>, Vec<String>) {
    let mut results = Vec::new();
    let mut reminders = Vec::new();
    for message in body["messages"].as_array().unwrap() {
        if format == "openai" {
            match message["role"].as_str() {
                Some("tool") => results.push(message["content"].as_str().unwrap().to_owned()),
                Some("user") => {
                    if let Some(text) = message["content"].as_str() {
                        if text.starts_with("<system-reminder>") {
                            reminders.push(text.to_owned());
                        }
                    }
                }
                _ => {}
            }
        } else if message["role"] == "user" {
            for block in message["content"].as_array().into_iter().flatten() {
                match block["type"].as_str() {
                    Some("tool_result") => results.push(match &block["content"] {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    }),
                    Some("text") => {
                        let text = block["text"].as_str().unwrap();
                        if text.starts_with("<system-reminder>") {
                            reminders.push(text.to_owned());
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    (results, reminders)
}

/// Runs one turn against a local mock of `format`, answering request `n` with
/// `respond(format, n)`, and returns every request body the model received.
async fn run_turn(
    format: &'static str,
    prompt: &str,
    respond: fn(&str, usize) -> String,
) -> Vec<Value> {
    run_turn_with(format, prompt, respond, |_| {}).await
}

async fn run_turn_with(
    format: &'static str,
    prompt: &str,
    respond: fn(&str, usize) -> String,
    configure: fn(&mut ToolLoopExecutor),
) -> Vec<Value> {
    let root = tempfile::tempdir().unwrap();
    let context = crate::services::session_messages::context(&root.path().join("data")).unwrap();
    let sessions = crate::runtime::SessionStore::new(context.db.clone());
    let session = sessions.create(root.path(), "fixture", "fixture").unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let received = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        if format == "openai" {
            "/v1/chat/completions"
        } else {
            "/v1/messages"
        },
        post(move |Json(body): Json<Value>| {
            let received = received.clone();
            async move {
                let mut requests = received.lock().await;
                let index = requests.len();
                requests.push(body);
                (
                    [("content-type", "text/event-stream")],
                    respond(format, index),
                )
                    .into_response()
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let provider = ResolvedProvider {
        provider: serde_json::from_value(json!({"id":"fixture","name":"Fixture","base_url":endpoint,"api_key":"fixture-only","api_format":format,"models":[],"enabled":true})).unwrap(),
        model: serde_json::from_value(json!({"id":"fixture","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false})).unwrap(),
    };
    let manager = crate::runtime::default_permissions();
    manager.set_mode(PermissionMode::BypassPermissions);
    let (tx, mut events) = mpsc::channel(128);
    let drain = tokio::spawn(async move { while events.recv().await.is_some() {} });
    let mut executor = ToolLoopExecutor::new(
        provider,
        vec![json!({"role":"user","origin":"typed","content":prompt})],
        None,
        512,
        tx,
        root.path().to_string_lossy().into_owned(),
        ReasoningMode::Standard,
    )
    .with_conv_id(session)
    .with_search_config_path(root.path().join("data/config.json"))
    .with_permission_manager(manager);
    configure(&mut executor);
    let output = tokio::time::timeout(Duration::from_secs(60), executor.execute())
        .await
        .unwrap()
        .unwrap()
        .0;
    assert!(output.contains("COMPLETE"), "{format}: {output}");
    drop(executor);
    drain.await.unwrap();
    server.abort();
    let requests = requests.lock().await.clone();
    requests
}

#[tokio::test]
async fn turn_writes_reach_both_protocols_only_after_success() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    fn respond(format: &str, index: usize) -> String {
        let call = match index {
            0 => Some((
                "Edit",
                json!({"file_path":"missing.txt","old_string":"x","new_string":"y"}),
            )),
            1 => Some(("ToolLoad", json!({"names":["ApplyPatch"]}))),
            2 => Some(("Write", json!({"file_path":"written.txt","content":"x"}))),
            3 => Some((
                "ApplyPatch",
                json!({"patch":"*** Begin Patch\n*** Add File: added.txt\n+y\n*** End Patch"}),
            )),
            _ => None,
        };
        scripted(
            format,
            call.map(|(name, input)| (format!("write-{index}"), name, input.to_string())),
        )
    }
    for format in ["openai", "anthropic"] {
        let requests = run_turn(format, "Make the requested edits", respond).await;
        assert_eq!(requests.len(), 5);
        for (index, request) in requests.iter().enumerate() {
            let (results, reminders) = tool_results_and_reminders(format, request);
            let marker = "Direct file writes this turn";
            assert!(!results.iter().any(|result| result.contains(marker)));
            let paths = reminders
                .iter()
                .filter(|text| text.contains(marker))
                .collect::<Vec<_>>();
            assert_eq!(
                paths.len(),
                index.saturating_sub(2),
                "{format}: {reminders:?} {results:?}"
            );
            assert!(!paths.iter().any(|text| text.contains("missing.txt")));
            if index >= 3 {
                assert!(paths[0].contains("written.txt"));
            }
            if index == 4 {
                assert!(paths[1].contains("added.txt"));
            }
        }
    }
}

#[tokio::test]
async fn bash_coaching_is_a_separate_reminder_on_both_protocols() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    for format in ["openai", "anthropic"] {
        let requests = run_turn(format, "List the files", stream).await;
        assert_eq!(requests.len(), COMMANDS.len() + 1, "{format}");
        let (results, reminders) = tool_results_and_reminders(format, &requests[COMMANDS.len()]);
        assert_eq!(results.len(), COMMANDS.len(), "{format}: {results:?}");
        for result in &results {
            for host_text in [
                "Metadata:",
                "duration_ms",
                "note",
                "Avoid serial",
                "ALREADY",
            ] {
                assert!(!result.contains(host_text), "{format}: {result}");
            }
        }
        // First turn: the redundant `cd`; third turn: three read-only turns in
        // a row. The second turn's lone read-only notice depends on which
        // read alternatives this executor offers, so it is not pinned here.
        let first = &tool_results_and_reminders(format, &requests[1]).1;
        assert_eq!(first.len(), 1, "{format}: {first:?}");
        assert!(
            first[0].contains("Your foreground Bash shell is ALREADY in"),
            "{format}: {first:?}"
        );
        let last = reminders.last().unwrap();
        assert!(
            last.contains("Several read-only shell commands ran one per turn."),
            "{format}: {reminders:?}"
        );
        assert!(!last.contains("ALREADY"), "{format}: {last}");
    }
}

#[tokio::test]
async fn bash_coaching_missing_path_only_after_failed_stderr() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    fn respond(format: &str, index: usize) -> String {
        let commands = [
            "echo 'No such file or directory'; false",
            "echo 'No such file or directory' >&2",
            "echo 'Permission denied' >&2; false",
            "echo 'No such file or directory' >&2; false",
            "echo 'error: could not find `Cargo.toml` in `/project` or any parent directory' >&2; false",
            "echo 'npm error enoent Could not read package.json: Error: ENOENT' >&2; false",
            "echo 'fatal: not a git repository (or any of the parent directories): .git' >&2; false",
        ];
        let call = commands.get(index).map(|command| {
            (
                format!("path-{index}"),
                "Bash",
                json!({"command":command,"shell":"bash"}).to_string(),
            )
        });
        scripted(format, call)
    }
    for format in ["openai", "anthropic"] {
        let requests = run_turn(format, "Check paths", respond).await;
        assert_eq!(requests.len(), 8);
        for (index, request) in requests.iter().enumerate() {
            let (results, notices) = tool_results_and_reminders(format, request);
            let hint = crate::tools::background_shell::MISSING_PATH_NOTICE;
            assert!(!results.iter().any(|text| text.contains(hint)));
            assert_eq!(
                notices.iter().filter(|text| text.contains(hint)).count(),
                index.saturating_sub(3).min(3),
                "{format} request {index}: {notices:?}"
            );
        }
    }
}

#[tokio::test]
async fn recovery_advises_before_ssh_and_redirects_after_compound_shell_failure() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    fn respond(format: &str, index: usize) -> String {
        let call = match index {
            0 => Some((
                "ssh-shell".into(),
                "Bash",
                json!({"shell":"bash", "command":"pwd; /nonexistent/ssh fixture uptime"})
                    .to_string(),
            )),
            1 => Some((
                "load".into(),
                "ToolLoad",
                json!({"names":["SSH"]}).to_string(),
            )),
            2 => Some((
                "profiles".into(),
                "SSH",
                json!({"action":"list"}).to_string(),
            )),
            _ => None,
        };
        scripted(format, call)
    }
    for format in ["openai", "anthropic"] {
        let requests = run_turn(format, "用 SSH 连接已有服务器并执行 uptime", respond).await;
        assert_eq!(requests.len(), 4);
        let first = tool_results_and_reminders(format, &requests[0]).1;
        assert!(
            first.iter().any(|s| s.contains("Task-specific tool: SSH")
                && s.contains("ToolLoad")
                && s.contains("list")),
            "{format}: {first:?}"
        );
        let (results, notices) = tool_results_and_reminders(format, &requests[1]);
        assert_eq!(results.len(), 1);
        assert!(!results[0].contains("saved profiles"));
        let path_hints = notices
            .iter()
            .filter(|text| text.contains(crate::tools::background_shell::MISSING_PATH_NOTICE))
            .count();
        assert_eq!(
            path_hints,
            usize::from(results[0].contains("No such file or directory"))
        );
        assert_eq!(notices.len(), first.len() + 1 + path_hints);
        assert!(notices[first.len()..]
            .iter()
            .any(|text| text.contains("shell command using ssh failed")));
        let (results, notices) = tool_results_and_reminders(format, &requests[3]);
        assert!(results.last().unwrap().contains("connections"));
        assert_eq!(
            notices
                .iter()
                .filter(|n| n.contains("saved profiles"))
                .count(),
            2
        );
    }
}

#[tokio::test]
async fn vault_status_without_access_reminds_once_after_the_real_brush_failure() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    fn respond(format: &str, index: usize) -> String {
        let commands = [
            "echo 'No Vault access in this call; lock state unknown.' >&2; false",
            "dc-vault status --json",
            "dc-vault --json status",
        ];
        let call = commands.get(index).map(|command| {
            (
                format!("status-{index}"),
                "Bash",
                json!({"command":command,"shell":"brush"}).to_string(),
            )
        });
        scripted(format, call)
    }
    for format in ["openai", "anthropic"] {
        // Use the embedded Brush host: the test binary has no `dcl brush` role.
        let requests = run_turn_with(format, "Check status", respond, |executor| {
            executor.search_config_path = None;
        })
        .await;
        assert_eq!(requests.len(), 4);
        for (step, request) in requests.iter().enumerate().skip(1) {
            let (results, reminders) = tool_results_and_reminders(format, request);
            let last = results.last().unwrap();
            assert!(last.contains("lock state unknown"), "{format}: {last}");
            assert!(!last.contains("Stop Vault-dependent operations"));
            let notices = reminders
                .iter()
                .filter(|text| text.contains("Stop Vault-dependent operations"))
                .collect::<Vec<_>>();
            assert_eq!(
                notices.len(),
                usize::from(step > 1),
                "{format}: {reminders:?}"
            );
            if let Some(hint) = notices.first() {
                assert!(hint.contains("new message directly in the idle local terminal"));
                assert!(hint.contains("Do not request a /vault unlock"));
                assert!(hint.contains("Continue independent work"));
                assert!(!hint.contains("Vault is locked"));
            }
        }
    }
}

#[tokio::test]
async fn cua_js_skill_reminder_follows_the_tool_load_result_on_both_protocols() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    fn respond(format: &str, index: usize) -> String {
        let call = (index == 0).then(|| {
            (
                "load-cua".to_owned(),
                "ToolLoad",
                json!({"names": ["cua_js"]}).to_string(),
            )
        });
        scripted(format, call)
    }
    for format in ["openai", "anthropic"] {
        let requests = run_turn(format, "Inspect the desktop", respond).await;
        assert_eq!(requests.len(), 2, "{format}");
        let (results, reminders) = tool_results_and_reminders(format, &requests[1]);
        assert_eq!(results.len(), 1, "{format}: {results:?}");
        assert!(
            results[0].contains("Loaded cua_js, cua_js_reset."),
            "{format}: {results:?}"
        );
        assert!(
            !results[0].contains("computer-use"),
            "{format}: {results:?}"
        );
        let skill = reminders
            .iter()
            .filter(|text| text.contains(r#"Skill({"skill": "computer-use"})"#))
            .count();
        assert_eq!(skill, 1, "{format}: {reminders:?}");
    }
}
