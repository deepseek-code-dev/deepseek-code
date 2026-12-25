#![cfg(unix)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const DCLITE: &str = env!("CARGO_BIN_EXE_dclite");

#[test]
fn help_and_version_use_the_installed_command_name() {
    let version = Command::new(DCLITE).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert_eq!(
        version.stdout,
        concat!("dclite ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
    let help = Command::new(DCLITE).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(help.stdout.starts_with(b"dclite "));
}

fn call(name: &str, command: &str) -> Value {
    json!({"finish_reason":"tool_calls", "message":{
        "role":"assistant", "content":null, "reasoning_content":"keep this",
        "tool_calls":[{"type":"function", "id":"test-id", "function":{
            "name":name, "arguments":json!({"command":command}).to_string()
        }}]
    }})
}

fn chat(allow: Option<&str>, replies: &[Value]) -> (Output, Vec<Value>) {
    let bodies = replies
        .iter()
        .map(|choice| json!({"choices":[choice]}).to_string())
        .collect::<Vec<_>>();
    exchange(allow, &bodies, "/chat/completions", |cli, base, _| {
        cli.env("DC_URL", format!("{base}/chat/completions"))
            .env("DC_MODEL", "local");
    })
}

fn exchange(
    allow: Option<&str>,
    replies: &[String],
    path: &str,
    setup: impl FnOnce(&mut Command, &str, &std::path::Path),
) -> (Output, Vec<Value>) {
    let dir = tempfile::tempdir().unwrap();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let mut cli = Command::new(DCLITE);
    cli.env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("HOME", dir.path())
        .env("DC_PARENT_ONLY", "not inherited")
        .current_dir(dir.path())
        .args(["-p", "check \"quoted\" text\nnext"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    setup(
        &mut cli,
        &format!("http://{}", server.local_addr().unwrap()),
        dir.path(),
    );
    let config = dir.path().join(".deepseek-code/config/config.json");
    let saved = std::fs::read(&config).ok();
    match allow {
        Some("bypass") => &mut cli,
        Some(approval) => cli.args(["--allow-command", approval]),
        None => cli.arg("--ask"),
    };
    let mut child = cli.spawn().unwrap();
    let mut requests = vec![];
    let deadline = Instant::now() + Duration::from_secs(8);
    for body in replies {
        let mut conn = loop {
            if let Ok((conn, _)) = server.accept() {
                break conn;
            }
            assert!(
                child.try_wait().unwrap().is_none(),
                "early exit: {:?}",
                child.wait_with_output()
            );
            assert!(Instant::now() < deadline, "missing request");
            std::thread::sleep(Duration::from_millis(10));
        };
        conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut reader = BufReader::new(&conn);
        let mut len = None;
        let mut headers = vec![];
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        assert_eq!(request_line.trim(), format!("POST {path} HTTP/1.1"));
        for line in reader.by_ref().lines() {
            let line = line.unwrap().to_ascii_lowercase();
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("content-length: ") {
                len = Some(value.parse::<usize>().unwrap());
            }
            headers.push(line);
        }
        let key = match path {
            _ if saved.is_none() => None,
            _ if path.ends_with("/responses") => Some("authorization: bearer fixture"),
            _ if path.ends_with("/messages") => Some("x-api-key: fixture"),
            _ if path.ends_with(":generateContent") => Some("x-goog-api-key: fixture"),
            _ => None,
        };
        if let Some(key) = key {
            assert!(headers.iter().any(|v| v == key));
        } else {
            assert!(!headers.iter().any(|v| v.starts_with("authorization:")));
        }
        let mut bytes = vec![0; len.unwrap()];
        reader.read_exact(&mut bytes).unwrap();
        requests.push(serde_json::from_slice(&bytes).unwrap());
        write!(
            conn,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    }
    drop(server);
    let output = child.wait_with_output().unwrap();
    assert_eq!(std::fs::read(&config).ok(), saved);
    (output, requests)
}

#[test]
fn only_bash_and_real_output_reach_the_model() {
    let command = r#"printf '%s' "${DC_PARENT_ONLY:-clean}"; exit 4"#;
    let first = call("Bash", command);
    let (result, requests) = chat(
        Some(command),
        &[
            first.clone(),
            json!({"finish_reason":"stop", "message":{"role":"assistant", "content":"done"}}),
        ],
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"done\n");
    for request in &requests {
        assert_eq!(request["tools"].as_array().unwrap().len(), 1);
        assert_eq!(request["tools"][0]["function"]["name"], "Bash");
        assert_eq!(
            request["messages"][0]["content"],
            "check \"quoted\" text\nnext"
        );
    }
    assert_eq!(requests[1]["messages"][1], first["message"]);
    let tool = &requests[1]["messages"][2];
    assert_eq!(tool["role"], "tool");
    assert_eq!(tool["tool_call_id"], "test-id");
    assert_eq!(
        serde_json::from_str::<Value>(tool["content"].as_str().unwrap()).unwrap(),
        json!({"output":"clean", "exit_code":4, "truncated":false})
    );
}

#[test]
fn no_unapproved_unknown_repeated_or_incomplete_calls() {
    let bash = call("Bash", "true");
    let mut cut_off = bash.clone();
    cut_off["finish_reason"] = json!("length");
    for (allow, replies, error) in [
        (None, vec![bash.clone()], "Bash denied"),
        (
            Some("true"),
            vec![call("Bash", "true; false")],
            "does not match",
        ),
        (Some("true"), vec![call("Read", "true")], "Unregistered"),
        (Some("true"), vec![cut_off], "Incomplete"),
        (Some("true"), vec![bash.clone(), bash], "Bash denied"),
        (None, vec![json!(3)], "Missing assistant"),
    ] {
        let (result, _) = chat(allow, &replies);
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(error),
            "{result:?}"
        );
    }
}

#[test]
fn commands_run_by_default_and_are_named_on_stderr() {
    let done = json!({"finish_reason":"stop", "message":{"role":"assistant", "content":"done"}});
    let (result, requests) = chat(
        Some("bypass"),
        &[call("Bash", "echo one"), call("Bash", "echo two"), done],
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"done\n");
    let shown = String::from_utf8_lossy(&result.stderr);
    assert!(
        shown.contains("echo one") && shown.contains("echo two"),
        "{shown}"
    );
    assert!(requests[2]["messages"].to_string().contains("two"));
}

#[test]
fn obsolete_lite_variables_and_cli_file_do_not_configure_dclite() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("cli.json"), r#"{"model":"p::old"}"#).unwrap();
    let output = Command::new(DCLITE)
        .env_clear()
        .env("DCL_LITE_URL", "http://127.0.0.1:1/v1/chat/completions")
        .env("DCL_LITE_MODEL", "old")
        .arg("--data-dir")
        .arg(dir.path())
        .args(["-p", "test"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("No matching enabled provider/model"));
    assert!(!config.join("config.json").exists());
}

#[test]
fn never_send_environment_credentials_over_http() {
    let home = tempfile::tempdir().unwrap();
    let result = Command::new(DCLITE)
        .env_clear()
        .env("HOME", home.path())
        .env("DC_BASE_URL", "http://127.0.0.1:1/test")
        .env("DC_MODEL", "local")
        .env("DC_API_KEY", "test-only")
        .args(["-p", "test"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Use HTTPS"));
}

fn saved(home: &std::path::Path, base: &str, api: &str) {
    let config = home.join(".deepseek-code/config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("cli.json"), "invalid obsolete file").unwrap();
    let model = |id| json!({"id":id,"name":id,"enabled":true,"supports_tools":true,"supports_streaming":true,"api":api});
    let provider = |id| {
        json!({"id":id,"name":id,"base_url":format!("{base}/proxy/v1"),"provider_type":"openai",
        "enabled":true,"is_default":false,"supports_web_search":false,"settings":{"apiKeyEnv":"TEST_AUTH"},
        "models":[model("first"),model("second")]})
    };
    std::fs::write(
        config.join("config.json"),
        json!({"providers":[provider("a"),provider("b")],
        "model":"b::second", "default_provider_id":"a", "effort":"high"})
        .to_string(),
    )
    .unwrap();
}

#[test]
fn saved_responses_and_codex_stream_replay_exact_call_and_output() {
    let item = json!({"type":"function_call","call_id":"c1","name":"Bash","arguments":"{\"command\":\"printf fixture-output\"}"});
    let final_item = json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"done"}]});
    for protocol in ["openai-responses", "openai-codex-responses"] {
        let stream = protocol == "openai-codex-responses";
        let reply = |item: &Value| {
            if stream {
                format!(
                    "data: {}\r\n\r\ndata: {}\r\n\r\n",
                    json!({"type":"response.output_item.done","item":item}),
                    json!({"type":"response.completed","response":{"status":"completed","output":[]}})
                )
            } else {
                json!({"status":"completed","output":[item]}).to_string()
            }
        };
        let (result, requests) = exchange(
            Some("printf fixture-output"),
            &[reply(&item), reply(&final_item)],
            "/proxy/v1/responses",
            |cli, base, home| {
                saved(home, base, protocol);
                cli.env("TEST_AUTH", "fixture");
            },
        );
        assert!(result.status.success(), "{result:?}");
        assert_eq!(result.stdout, b"done\n");
        assert_eq!(requests[0]["stream"], stream);
        assert_eq!(requests[0]["model"], "second");
        assert_eq!(requests[0]["reasoning"]["effort"], "high");
        assert_eq!(requests[0]["tools"][0]["name"], "Bash");
        assert_eq!(requests[1]["input"][1], item);
        assert_eq!(requests[1]["input"][2]["call_id"], "c1");
        assert!(requests[1]["input"][2]["output"]
            .as_str()
            .unwrap()
            .contains("fixture-output"));
    }
}

#[test]
fn messages_flags_override_env_and_replay_tool_result() {
    let replies = [json!({"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"t","name":"Bash","input":{"command":"printf checked"}}]}).to_string(),
        json!({"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"ok"}]}).to_string()];
    let (result, requests) = exchange(
        Some("printf checked"),
        &replies,
        "/proxy/v1/messages",
        |cli, base, home| {
            saved(home, base, "anthropic-messages");
            cli.env("DC_PROVIDER", "b")
                .env("DC_MODEL", "second")
                .env("TEST_AUTH", "fixture")
                .args(["--provider", "a", "--model", "first"]);
        },
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(requests[0]["model"], "first");
    assert_eq!(requests[1]["messages"][2]["content"][0]["tool_use_id"], "t");
    assert!(requests[1]["messages"][2]["content"][0]["content"]
        .as_str()
        .unwrap()
        .contains("checked"));
}

#[test]
fn gemini_runs_bash_and_keeps_the_thought_signature() {
    let reply = |part: Value| {
        json!({"candidates":[{"finishReason":"STOP","content":{"role":"model","parts":[part]}}]})
            .to_string()
    };
    let part = json!({"functionCall":{"name":"Bash","args":{"command":"printf checked"}},"thoughtSignature":"sig"});
    let (result, requests) = exchange(
        Some("printf checked"),
        &[reply(part.clone()), reply(json!({"text":"ok"}))],
        "/proxy/v1/models/second:generateContent",
        |cli, base, home| {
            saved(home, base, "google-generative-ai");
            cli.env("TEST_AUTH", "fixture");
        },
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"ok\n");
    let declared = &requests[0]["tools"][0]["functionDeclarations"];
    assert_eq!(declared.as_array().unwrap().len(), 1);
    assert_eq!(declared[0]["name"], "Bash");
    assert_eq!(requests[1]["contents"][1]["parts"][0], part);
    let output = &requests[1]["contents"][2]["parts"][0]["functionResponse"]["response"]["result"];
    assert!(output.as_str().unwrap().contains("checked"), "{output}");
}

#[test]
fn a_long_turn_is_compressed_before_the_window_is_full() {
    let choice = |choice: Value| json!({"choices":[choice]}).to_string();
    let stop = |text: &str| {
        choice(json!({"finish_reason":"stop","message":{"role":"assistant","content":text}}))
    };
    let (result, requests) = exchange(
        Some("bypass"),
        &[
            choice(call("Bash", "printf 'FOUND%05000d' 1")),
            stop("SUMMARY of FOUND"),
            choice(call("Bash", "printf second")),
            stop("done"),
        ],
        "/proxy/v1/chat/completions",
        |_, base, home| {
            saved(home, base, "openai-completions");
            let path = home.join(".deepseek-code/config/config.json");
            let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            config["providers"][1]["models"][1]["context_window"] = json!(2000);
            config["providers"][1]["settings"] = json!({});
            std::fs::write(path, config.to_string()).unwrap();
        },
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"done\n");
    assert!(String::from_utf8_lossy(&result.stderr).contains("Context compressed"));
    // The summary request offers no tools and holds the command and its output.
    assert!(requests[1].get("tools").is_none());
    let asked = requests[1]["messages"].as_array().unwrap();
    assert_eq!(asked.len(), 1);
    let asked = asked[0]["content"].as_str().unwrap();
    assert!(asked.contains("FOUND0") && asked.contains("check \"quoted\" text"));
    // The turn goes on from the summary and the prompt, then keeps its steps.
    let resumed = requests[2]["messages"].as_array().unwrap();
    assert_eq!(resumed.len(), 1);
    let resumed = resumed[0]["content"].as_str().unwrap();
    assert!(
        resumed.contains("SUMMARY of FOUND") && resumed.ends_with("check \"quoted\" text\nnext")
    );
    let last = requests[3]["messages"].as_array().unwrap();
    assert_eq!(last.len(), 3);
    assert!(last[0]["content"].as_str().unwrap().contains("SUMMARY"));
    assert!(last[2]["content"].as_str().unwrap().contains("second"));
}

#[test]
fn dc_protocol_selects_the_protocol_of_a_temporary_endpoint() {
    let message = json!({"type":"message","content":[{"type":"output_text","text":"ok"}]});
    let response = json!({"status":"completed","output":[message]});
    for (protocol, path, reply) in [
        ("openai-responses", "/v1/responses", response.to_string()),
        (
            "openai-codex-responses",
            "/v1/responses",
            format!("data: {}\n\n", json!({"type":"response.completed","response":response})),
        ),
        (
            "anthropic-messages",
            "/v1/messages",
            json!({"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"ok"}]}).to_string(),
        ),
        (
            "google-generative-ai",
            "/v1/models/local:generateContent",
            json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"ok"}]}}]}).to_string(),
        ),
    ] {
        let (result, _) = exchange(None, &[reply], path, |cli, base, _| {
            cli.env("DC_BASE_URL", format!("{base}/v1"))
                .env("DC_MODEL", "local")
                .env("DC_PROTOCOL", protocol);
        });
        assert!(result.status.success(), "{protocol}: {result:?}");
        assert_eq!(result.stdout, b"ok\n");
    }
    // A saved provider keeps its own protocol.
    let (result, _) = exchange(
        None,
        &[response.to_string()],
        "/proxy/v1/responses",
        |cli, base, home| {
            saved(home, base, "openai-responses");
            cli.env("TEST_AUTH", "fixture")
                .env("DC_PROTOCOL", "anthropic-messages");
        },
    );
    assert!(result.status.success(), "{result:?}");
}

#[test]
fn dc_override_drops_saved_auth_and_keeps_config_unchanged() {
    let (result, requests) = exchange(None, &[json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"ok"}}]}).to_string()], "/v1/chat/completions", |cli,base,home| {
        saved(home,"https://unused.invalid","openai-completions");
        cli.env("DC_BASE_URL",base).env("DC_PROVIDER","a").env("DC_MODEL","first").env("TEST_AUTH","not-for-this-receiver");
    });
    assert!(result.status.success(), "{result:?}");
    assert_eq!(requests[0]["model"], "first");
}
