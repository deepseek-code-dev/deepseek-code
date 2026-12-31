//! Exercise the actual replay/projection, tool runner, billing and recorder.
use deepseek_code_core::native_engine::request_recording::request_body;
use serde_json::{json, Value};
use std::{fs, path::Path, process::Stdio, time::Duration};
use tokio::process::Command;

#[path = "../../../runtime/tests/support/codex_server.rs"]
mod mock;
mod stable_prefix;

const CALLS: usize = 5;

#[tokio::test]
async fn switching_to_astra_and_back_preserves_websocket_reasoning_at_its_source() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    fs::write(dir.path().join("proof0.txt"), "switch proof").unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let source = "opencode-go/deepseek-v4.1-flash";
    let target = "gpt-6.3-astra";
    let summary = json!([{"type":"summary_text","text":"check proof"}]);
    let original = json!({"type":"reasoning","id":"rs_source","summary":summary,
        "content":[{"type":"reasoning_text","text":"check proof"}]});
    let mut tool = mock::tool(0);
    tool[1]["item"] = original.clone();
    tool[3]["response"]["output"][0] = original.clone();
    let mut steps = vec![tool, mock::answer(), mock::answer(), mock::answer()];
    for (step, model) in steps.iter_mut().zip([source, source, target, source]) {
        step.last_mut().unwrap()["response"]["model"] = json!(model);
    }
    let server = mock::Server::start(None, steps).await;
    let models = [source, target].map(|id| {
        json!({"id":id,"name":id,"api":"openai-codex-responses","enabled":true,
            "context_window":128000,"max_tokens":4096,"supports_web_search":false})
    });
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/providers.json"),
        json!([{"id":"fixture","name":"Fixture","base_url":server.base,"api_key":"fixture",
            "api_format":"openai","builtin_id":"openai","enabled":true,"models":models}])
        .to_string(),
    )
    .unwrap();
    for (flag, model) in [
        ("--session-id", source),
        ("--resume", target),
        ("--resume", source),
    ] {
        let mut cmd = cli(&data);
        cmd.arg("--path").arg(dir.path()).args([
            "--provider",
            "fixture",
            "--model",
            model,
            flag,
            &session,
            "--print",
            "Check proof",
        ]);
        let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let log = server.log.lock().unwrap();
    assert_eq!(log.sends.len(), 4);
    assert!(log.sends.iter().all(|send| send.socket.is_some()));
    let attempts = data
        .join("diagnostics/logs/request-attempts")
        .join(format!("{session}.jsonl"));
    let attempts = fs::read_to_string(attempts).unwrap();
    assert_eq!(attempts.matches(r#""transport":"websocket""#).count(), 4);
    for (index, model, expected) in [
        (2, target, json!({"type":"reasoning","summary":summary})),
        (3, source, original),
    ] {
        let body = &log.sends[index].body;
        assert_eq!(body["model"], model);
        let input = body["input"].as_array().unwrap();
        let pos = input.iter().position(|v| v["type"] == "reasoning").unwrap();
        assert_eq!(input[pos], expected);
        assert_eq!(input[pos + 1]["type"], "function_call");
        assert_eq!(input[pos + 2]["type"], "function_call_output");
        assert_eq!(input[pos + 1]["call_id"], input[pos + 2]["call_id"]);
        assert!(input[pos + 2]["output"]
            .to_string()
            .contains("switch proof"));
    }
}

#[tokio::test]
async fn media_mention_and_read_keep_incremental_websocket() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let server = mock::Server::start(None, vec![mock::tool(0), mock::answer()]).await;
    deepseek_code_core::data_layout::write_config_file(data.join("config/providers.json"),json!([{
        "id":"fixture","name":"Fixture","base_url":server.base,"api_key":"fixture","api_format":"openai","builtin_id":"openai","enabled":true,
        "models":[{"id":"gpt-5.4","name":"Fixture","api":"openai-codex-responses","enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false,"input":["text","audio"]}]
    }]).to_string()).unwrap();
    for name in ["proof0.txt", "sample.bin"] {
        fs::write(dir.path().join(name), b"RIFF1234WAVEabcd").unwrap();
    }
    let mut cmd = cli(&data);
    cmd.arg("--path").arg(dir.path()).args([
        "--print",
        "--provider",
        "fixture",
        "--model",
        "gpt-5.4",
        "Compare @sample.bin against the proof file.",
    ]);
    let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
        .await
        .unwrap()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = server.log.lock().unwrap();
    assert_eq!(log.sends.len(), 2);
    let first = &log.sends[0].body;
    let next = &log.sends[1].body;
    let audio =
        json!({"type":"input_audio","audio_url":"data:audio/wav;base64,UklGRjEyMzRXQVZFYWJjZA=="});
    assert!(
        first["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["content"].as_array().is_some_and(|a| a.contains(&audio))),
        "{}",
        first["input"]
    );
    assert_eq!(next["previous_response_id"], "resp_0");
    assert!(
        next["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["type"] == "function_call_output"
                && r["output"].as_array().is_some_and(|a| a.contains(&audio))),
        "{next}"
    );
}

#[tokio::test]
async fn media_mention_custom_provider_defaults_and_user_notice() {
    for (id, accepts) in [("gpt-6.3-astra", true), ("unlisted-audio-fixture", false)] {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let server = mock::Server::start(None, vec![mock::answer()]).await;
        deepseek_code_core::data_layout::write_config_file(data.join("config/providers.json"),json!([{
            "id":"fixture","name":"Fixture","base_url":server.base,"api_key":"fixture","api_format":"openai","enabled":true,
            "models":[{"id":id,"name":"Fixture","api":"openai-codex-responses","enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false}]
        }]).to_string()).unwrap();
        fs::write(dir.path().join("voice.mp3"), b"ID3sample").unwrap();
        let mut cmd = cli(&data);
        cmd.arg("--path").arg(dir.path()).args([
            "--print",
            "--provider",
            "fixture",
            "--model",
            id,
            "Listen to @voice.mp3",
        ]);
        let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
            .await
            .unwrap()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stderr}");
        let log = server.log.lock().unwrap();
        assert_eq!(log.sends.len(), 1);
        let request = log.sends[0].body["input"].to_string();
        assert_eq!(request.contains("data:audio/mpeg;base64,"), accepts);
        assert_eq!(
            stderr
                .lines()
                .filter(|s| s.contains("voice.mp3") && s.contains("enable Audio"))
                .count(),
            usize::from(!accepts),
            "{stderr}"
        );
    }
}

fn cli(data: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dcl"));
    command
        .arg("--data-dir")
        .arg(data)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("DEEPSEEK_CODE") {
            command.env_remove(key);
        }
    }
    command
}

#[tokio::test]
async fn print_continues_after_incremental_connection_expiry_without_replaying_output() {
    for code in [
        "websocket_connection_limit_reached",
        "previous_response_not_found",
    ] {
        for kind in ["private", "text", "tool", "completed tool"] {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("data");
            fs::write(dir.path().join("proof0.txt"), "initial proof").unwrap();
            let mut failed = vec![
                json!({"type":"codex.rate_limits"}),
                json!({"type":"codex.response.metadata"}),
                mock::tool(1)[0].clone(),
                json!({"type":"response.in_progress"}),
                json!({"type":"response.output_item.added","item":{"type":"reasoning","encrypted_content":"abandoned","summary":[]}}),
            ];
            match kind {
                "text" => failed.push(json!({"type":"response.output_text.delta","delta":"PREFIX_ONCE"})),
                "tool" => failed.push(json!({"type":"response.output_item.added","item":{"type":"function_call","name":"Read","arguments":""}})),
                "completed tool" => failed.push(mock::tool(1)[2].clone()),
                _ => (),
            }
            failed.push(json!({"type":"error","status":400,"error":{"type":"invalid_request_error","code":code}}));
            let server =
                mock::Server::start(None, vec![mock::tool(0), failed, mock::answer()]).await;
            deepseek_code_core::data_layout::write_config_file(data.join("config/providers.json"),json!([{
                "id":"fixture","name":"Fixture","base_url":server.base,"api_key":"fixture","api_format":"openai","builtin_id":"openai","enabled":true,
                "models":[{"id":"gpt-5.4","name":"Fixture","api":"openai-codex-responses","enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false}]
            }]).to_string()).unwrap();
            let mut cmd = cli(&data);
            cmd.env("DEEPSEEK_CODE_RESPONSES_TRANSPORT", "auto")
                .arg("--path")
                .arg(dir.path())
                .args([
                    "--print",
                    "--record-requests",
                    "--provider",
                    "fixture",
                    "--model",
                    "gpt-5.4",
                    "hello",
                ]);
            let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
                .await
                .unwrap()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "{code} {kind}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(stdout.matches("FINAL_ANSWER").count(), 1);
            assert_eq!(
                stdout.matches("PREFIX_ONCE").count(),
                usize::from(kind == "text")
            );
            let log = server.log.lock().unwrap();
            assert_eq!(log.sends.len(), 3, "{code} {kind}");
            assert_eq!(log.sends[1].body["previous_response_id"], "resp_0");
            assert_eq!(log.sends[2].socket, Some(2));
            let next = &log.sends[2].body;
            assert!(next.get("previous_response_id").is_none());
            let input = next["input"].as_array().unwrap();
            assert_eq!(
                input
                    .iter()
                    .filter(|item| item["type"] == "function_call_output"
                        && item["call_id"] == "call_0")
                    .count(),
                1
            );
            assert!(!input.iter().any(|item| item["call_id"] == "call_1"));
            assert!(!next.to_string().contains("abandoned"));
            assert_eq!(next.to_string().contains("PREFIX_ONCE"), kind == "text");
            let mut original = log.sends[0].body["input"].as_array().unwrap().clone();
            original.extend(
                mock::tool(0)[3]["response"]["output"]
                    .as_array()
                    .unwrap()
                    .clone(),
            );
            original.extend(log.sends[1].body["input"].as_array().unwrap().clone());
            assert_eq!(input == &original, kind == "private", "{code} {kind}");
        }
    }
}

#[tokio::test]
async fn print_proxy_loss_recovers_like_a_disconnect_and_protects_tools() {
    for (api, kind) in [
        ("openai-codex-responses", "private"),
        ("openai-codex-responses", "summary"),
        ("openai-codex-responses", "text"),
        ("openai-codex-responses", "tool"),
        ("openai-codex-responses", "hosted"),
        ("openai-responses", "text"),
        ("openai-responses", "tool"),
        ("openai-responses", "hosted"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let mut failed = vec![
            json!({"type":"codex.rate_limits"}),
            json!({"type":"codex.response.metadata"}),
            mock::tool(0)[0].clone(),
            json!({"type":"response.in_progress"}),
            json!({"type":"response.output_item.added","item":{"type":"reasoning","content":[],"encrypted_content":"opaque","summary":[]}}),
        ];
        match kind {
            "summary"=>failed.push(json!({"type":"response.reasoning_summary_text.delta","delta":"summary"})),
            "text"=>failed.push(json!({"type":"response.output_text.delta","delta":"text"})),
            "tool"=>failed.push(json!({"type":"response.output_item.added","item":{"type":"function_call","name":"Read","arguments":""}})),
            "hosted"=>failed.push(json!({"type":"response.output_item.added","item":{"type":"web_search_call"}})),
            _=>(),
        }
        failed.push(json!({"type":"error","status":502,"error":{"type":"server_error","code":"websocket_error","message":"Upstream WebSocket closed"}}));
        let server = mock::Server::start(None, vec![failed, mock::answer()]).await;
        deepseek_code_core::data_layout::write_config_file(data.join("config/providers.json"),json!([{
            "id":"fixture","name":"Fixture","base_url":server.base,"api_key":"fixture","api_format":"openai","builtin_id":"openai","enabled":true,
            "models":[{"id":"gpt-5.4","name":"Fixture","api":api,"enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false}]
        }]).to_string()).unwrap();
        let mut cmd = cli(&data);
        cmd.env("DEEPSEEK_CODE_RESPONSES_TRANSPORT", "auto")
            .arg("--path")
            .arg(dir.path())
            .args([
                "--print",
                "--provider",
                "fixture",
                "--model",
                "gpt-5.4",
                "hello",
            ]);
        let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
            .await
            .unwrap()
            .unwrap();
        let log = server.log.lock().unwrap();
        // A local function whose arguments never finished did not run either.
        let recovered = kind != "hosted";
        assert_eq!(
            out.status.success(),
            recovered,
            "{kind}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout)
                .matches("FINAL_ANSWER")
                .count(),
            usize::from(recovered)
        );
        if recovered {
            assert_eq!(log.sends.len(), 2, "{kind}");
            assert_eq!(log.sends[1].socket, Some(2));
            // Delivered text is continued, not generated again.
            assert_eq!(log.sends[0].body == log.sends[1].body, kind != "text");
        } else {
            assert_eq!(log.sends.len(), 1, "{kind}");
        }
    }
}

#[tokio::test]
async fn print_retries_reasoning_continues_codex_text_and_protects_tools() {
    for (api, mode) in [
        ("openai-codex-responses", "http"),
        ("openai-codex-responses", "auto"),
        ("openai-responses", "auto"),
    ] {
        let codex = api == "openai-codex-responses";
        for kind in [
            "reasoning",
            "summary",
            "text",
            "tool",
            "completed_tool",
            "arguments",
            "text_tool",
        ] {
            let root = tempfile::tempdir().unwrap();
            let data = root.path().join("data");
            let mut first = mock::tool(0)[..2].to_vec();
            if kind != "reasoning" {
                first.push(json!({"type":"response.reasoning_summary_text.delta","delta":"DROPPED_SUMMARY"}));
            }
            if matches!(kind, "text" | "text_tool") {
                first.push(json!({"type":"response.output_text.delta","delta":"VISIBLE_ONCE"}));
            }
            match kind {
                "completed_tool" => first.push(mock::tool(0)[2].clone()),
                "tool" | "text_tool" => first.push(json!({"type":"response.output_item.added","item":{"type":"function_call","name":"Read","arguments":""}})),
                "arguments" => first.push(json!({"type":"response.function_call_arguments.delta","delta":"{"})),
                _ => {}
            }
            first.push(if mode == "http" {
                json!("chunked_disconnect")
            } else {
                json!("disconnect")
            });
            let server = mock::Server::start(None, vec![first, mock::answer()]).await;
            deepseek_code_core::data_layout::write_config_file(data.join("config/providers.json"), json!([{
                "id":"fixture","name":"Fixture","base_url":server.base,"api_key":"fixture","api_format":"openai","builtin_id":"openai","enabled":true,
                "models":[{"id":"gpt-5.4","name":"Fixture","api":api,"enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false,"supports_vision":false}]
            }]).to_string()).unwrap();
            let mut cmd = cli(&data);
            cmd.env("DEEPSEEK_CODE_RESPONSES_TRANSPORT", mode)
                .arg("--path")
                .arg(root.path())
                .args([
                    "--print",
                    "--output-format",
                    "stream-json",
                    "--provider",
                    "fixture",
                    "--model",
                    "gpt-5.4",
                    "hello",
                ]);
            let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
                .await
                .unwrap()
                .unwrap();
            let stdout = String::from_utf8(out.stdout).unwrap();
            let results: Vec<_> = stdout
                .lines()
                .filter_map(|s| serde_json::from_str::<Value>(s).ok())
                .filter(|v| v["type"] == "result")
                .collect();
            let resume = matches!(kind, "text" | "text_tool");
            // Unfinished local arguments may be requested again; a finished call may not.
            let success = matches!(kind, "reasoning" | "tool" | "arguments")
                || (codex && kind == "summary")
                || resume;
            let log = server.log.lock().unwrap();
            assert_eq!(
                log.sends.len(),
                if success { 2 } else { 1 },
                "{mode} {kind}: {results:?}"
            );
            assert!(log
                .sends
                .iter()
                .all(|s| s.socket.is_some() == (mode == "auto")));
            assert_eq!(out.status.success(), success, "{mode} {kind}: {results:?}");
            assert_eq!(results.len(), 1);
            if success {
                let next = &log.sends[1].body;
                assert!(next.get("previous_response_id").is_none());
                if resume {
                    assert_eq!(results[0]["result"], "VISIBLE_ONCEFINAL_ANSWER");
                    let input = next["input"].as_array().unwrap();
                    assert_eq!(input[input.len() - 2]["role"], "assistant");
                    assert_eq!(next["input"].to_string().matches("VISIBLE_ONCE").count(), 1);
                    assert!(input
                        .last()
                        .unwrap()
                        .to_string()
                        .contains("without repeating"));
                } else {
                    assert_eq!(results[0]["result"], "FINAL_ANSWER");
                    assert_eq!(&log.sends[0].body, next);
                }
            } else {
                assert_eq!(results[0]["stop_reason"], "stream_error");
                assert!(!stdout.contains("FINAL_ANSWER"));
            }
        }
    }
}

#[tokio::test]
async fn codex_summary_replacement_uses_only_remaining_connection_attempts() {
    for retries in 0..=2 {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        fs::create_dir(root.path().join("config")).unwrap();
        fs::write(
            root.path().join("config/orchestration.toml"),
            include_str!("../../../../config/orchestration.toml")
                .replace("max_retries = 7", &format!("max_retries = {retries}"))
                .replace("retry_base_backoff_ms = 2000", "retry_base_backoff_ms = 10"),
        )
        .unwrap();
        let summary = vec![
            json!({"type":"response.reasoning_summary_text.delta","delta":"ABANDONED"}),
            json!("chunked_disconnect"),
        ];
        let prelude = vec![mock::tool(0)[0].clone(), json!("disconnect")];
        let server = mock::Server::start(None, vec![summary, prelude, mock::answer()]).await;
        deepseek_code_core::data_layout::write_config_file(data.join("config/providers.json"), json!([{
            "id":"fixture","name":"Fixture","base_url":server.base,"api_key":"fixture","api_format":"openai","builtin_id":"openai","enabled":true,
            "models":[{"id":"gpt-5.4","name":"Fixture","api":"openai-codex-responses","enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false}]
        }]).to_string()).unwrap();
        let mut cmd = cli(&data);
        cmd.current_dir(root.path())
            .env("DEEPSEEK_CODE_RESPONSES_TRANSPORT", "http")
            .args(["--print", "--model", "fixture::gpt-5.4", "hello"]);
        let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
            .await
            .unwrap()
            .unwrap();
        let log = server.log.lock().unwrap();
        assert_eq!(log.sends.len(), retries + 1, "retries={retries}");
        assert!(log.sends.iter().all(|s| s.body == log.sends[0].body));
        assert_eq!(out.status.success(), retries == 2);
        if retries == 2 {
            assert_eq!(
                String::from_utf8(out.stdout).unwrap().trim(),
                "FINAL_ANSWER"
            );
        }
    }
}

async fn exercise(root: &Path, mode: &str) -> Value {
    let mut script = (0..CALLS).map(mock::tool).collect::<Vec<_>>();
    script.push(mock::answer());
    let server = mock::Server::start(None, script).await;
    let data = root.join(mode);
    let id = uuid::Uuid::new_v4().to_string();
    let proxy = mode == "proxy";
    let tunnel = matches!(mode, "http-tunnel" | "socks5");
    let websocket = tunnel || matches!(mode, "auto" | "ordinary");
    let api = if mode == "ordinary" {
        "openai-responses"
    } else {
        "openai-codex-responses"
    };
    let target = reqwest::Url::parse(&server.base).unwrap();
    let (tunnel_address, tunnels) =
        mock::tunnel_proxy(target.socket_addrs(|| None).unwrap()[0]).await;
    let base = if proxy {
        "http://127.0.0.1:1/v1".to_owned()
    } else if tunnel {
        // Only the proxy knows this host.
        format!("http://provider.invalid{}", target.path())
    } else {
        server.base.clone()
    };
    deepseek_code_core::data_layout::write_config_file(data.join("config/providers.json"),json!([{
        "id":"fixture","name":"Fixture","base_url":base,"api_key":"fixture-key-not-for-records","api_format":"openai","builtin_id":"openai","enabled":true,
        "models":[{"id":"gpt-5.4","name":"Fixture","api":api,"enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false,"supports_vision":false}]
    }]).to_string()).unwrap();
    let mut cmd = cli(&data);
    if proxy {
        cmd.env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .env_remove("http_proxy")
            .env(
                "HTTP_PROXY",
                reqwest::Url::parse(&server.base)
                    .unwrap()
                    .origin()
                    .ascii_serialization(),
            );
    } else if tunnel {
        for name in ["NO_PROXY", "no_proxy", "http_proxy", "all_proxy"] {
            cmd.env_remove(name);
        }
        if mode == "socks5" {
            cmd.env_remove("HTTP_PROXY")
                .env("ALL_PROXY", format!("socks5h://{tunnel_address}"));
        } else {
            cmd.env("HTTP_PROXY", format!("http://user:secret@{tunnel_address}"));
        }
    } else if mode == "http" {
        cmd.env("DEEPSEEK_CODE_RESPONSES_TRANSPORT", "http");
    }
    cmd.arg("--path").arg(root).args([
        "--print",
        "--output-format",
        "stream-json",
        "--provider",
        "fixture",
        "--model",
        "gpt-5.4",
        "--record-requests",
        "--session-id",
        &id,
        "Read the five proof files.",
    ]);
    let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
        .await
        .unwrap()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{mode}: {}\n{stdout}",
        String::from_utf8_lossy(&out.stderr)
    );
    let events = stdout
        .lines()
        .filter(|l| l.starts_with('{'))
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect::<Vec<_>>();
    let result = events.iter().find(|e| e["type"] == "result").unwrap();
    assert_eq!(result["result"], "FINAL_ANSWER", "{result}");
    assert_eq!(result["usage"]["input_including_cache"], 600, "{result}");
    assert_eq!(result["usage"]["output"], 42);
    let mut blocks = Vec::new();
    let mut invocations = Vec::new();
    for event in events
        .iter()
        .filter(|e| matches!(e["type"].as_str(), Some("assistant" | "user")))
    {
        for block in event["message"]["content"].as_array().unwrap() {
            // The SDK generates a fresh per-turn UUID, not the provider call_id.
            // Check each result link before comparing occurrence order across runs.
            let mut block = block.clone();
            if block["type"] == "tool_use" {
                assert!(block["id"].is_string() && !invocations.contains(&block["id"]));
                invocations.push(block["id"].clone());
                block["id"] = json!(invocations.len() - 1);
            } else if block["type"] == "tool_result" {
                let index = invocations
                    .iter()
                    .position(|id| id == &block["tool_use_id"])
                    .unwrap();
                block["tool_use_id"] = json!(index);
            }
            blocks.push(block);
        }
    }
    assert_eq!(
        blocks
            .iter()
            .filter(|b| b["type"] == "tool_use" && b["name"] == "Read")
            .count(),
        CALLS
    );
    for index in 0..CALLS {
        assert!(
            blocks.iter().any(|b| b["type"] == "tool_result"
                && b["tool_use_id"] == index
                && b["content"]
                    .as_str()
                    .is_some_and(|s| s.contains(&format!("READ_PROOF_{index}")))),
            "{blocks:?}"
        );
    }
    let transport = if websocket { "websocket" } else { "http" };
    let listed = cli(&data).args(["requests", &id]).output().await.unwrap();
    assert!(listed.status.success());
    let listing = String::from_utf8(listed.stdout).unwrap();
    assert_eq!(
        listing.matches(&format!("transport={transport}")).count(),
        CALLS + 1,
        "{listing}"
    );
    let mut records = fs::read_dir(data.join("diagnostics/request-records").join(&id))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".meta.json"))
        .collect::<Vec<_>>();
    records.sort();
    let log = server.log.lock().unwrap();
    assert_eq!(records.len(), CALLS + 1);
    assert_eq!(log.sends.len(), records.len());
    let mut incremental = 0;
    let mut prefix = Vec::new();
    for (i, (path, send)) in records.iter().zip(&log.sends).enumerate() {
        let read = |suffix: &str| {
            let text = if suffix == ".request.json" {
                String::from_utf8(request_body(path).unwrap()).unwrap()
            } else {
                fs::read_to_string(path.to_string_lossy().replace(".meta.json", suffix)).unwrap()
            };
            assert!(
                !text.contains("fixture-key-not-for-records")
                    && !text.contains("\"authorization\"")
            );
            serde_json::from_str::<Value>(&text).unwrap()
        };
        let meta = read(".meta.json");
        let full = read(".request.json");
        read(".headers.json");
        assert_eq!(meta["transport"], transport);
        assert_eq!(meta["sends"].as_array().unwrap().len(), 1);
        assert_eq!(meta["stream_completed"], true);
        assert_eq!(meta["bytes_sent"], send.bytes);
        assert_eq!(
            meta["previous_response_id"],
            send.body["previous_response_id"]
        );
        assert_eq!(
            meta["incremental"],
            send.body["previous_response_id"].is_string()
        );
        assert_eq!(send.socket, websocket.then_some(1));
        // Only Codex projects the instructions into a leading developer item.
        let initial = if mode == "ordinary" { 1 } else { 2 };
        assert!(full["input"].as_array().unwrap().len() >= initial + i * 3);
        assert_eq!(full["stream"], true);
        assert!(full.get("previous_response_id").is_none());
        println!(
            "mode={mode} request={} incremental={} reason={} bytes={} logical_bytes={}",
            i + 1,
            meta["incremental"],
            meta["full_reason"],
            send.bytes,
            full.to_string().len()
        );
        if meta["incremental"] == true {
            incremental += 1;
            assert_eq!(meta["previous_response_id"], format!("resp_{}", i - 1));
            // dcl may append a reminder after the tool result. Check the entire
            // suffix against the record, not just a guessed last input item.
            let delta = full["input"]
                .as_array()
                .unwrap()
                .strip_prefix(prefix.as_slice())
                .unwrap();
            let output = &delta[0];
            assert_eq!(output["type"], "function_call_output");
            assert_eq!(output["call_id"], format!("call_{}", i - 1));
            assert_eq!(send.body["input"], json!(delta));
            println!("request={} exact_delta_items={}", i + 1, delta.len());
        } else {
            assert_eq!(send.body["input"], full["input"]);
        }
        prefix = full["input"].as_array().unwrap().clone();
        prefix.extend(
            mock::tool(i)[3]["response"]["output"]
                .as_array()
                .unwrap()
                .iter()
                .cloned(),
        );
    }
    assert_eq!(log.gets.len(), usize::from(websocket));
    let tunnels = tunnels.lock().unwrap();
    match mode {
        "http-tunnel" => assert!(tunnels
            .iter()
            .any(|line| line == "CONNECT provider.invalid:80 HTTP/1.1")),
        "socks5" => assert!(tunnels
            .iter()
            .any(|line| line == "socks5 provider.invalid:80")),
        _ => assert!(tunnels.is_empty()),
    }
    assert_eq!(incremental, if websocket { CALLS } else { 0 });
    json!({"messages":blocks,"usage":result["usage"],"result":result["result"]})
}

#[tokio::test]
async fn dcl_tool_loop_incremental_recording_and_http_equivalence() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..CALLS {
        fs::write(
            root.path().join(format!("proof{i}.txt")),
            format!("READ_PROOF_{i}\n"),
        )
        .unwrap();
    }
    let ws = exercise(root.path(), "auto").await;
    assert_eq!(ws, exercise(root.path(), "ordinary").await);
    assert_eq!(ws, exercise(root.path(), "http").await);
    assert_eq!(ws, exercise(root.path(), "proxy").await);
    assert_eq!(ws, exercise(root.path(), "http-tunnel").await);
    assert_eq!(ws, exercise(root.path(), "socks5").await);
}
#[tokio::test]
async fn responses_visible_disconnect_uses_only_remaining_connection_attempts() {
    for retries in 0..=2 {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        fs::create_dir(root.path().join("config")).unwrap();
        fs::write(
            root.path().join("config/orchestration.toml"),
            include_str!("../../../../config/orchestration.toml")
                .replace("max_retries = 7", &format!("max_retries = {retries}"))
                .replace("retry_base_backoff_ms = 2000", "retry_base_backoff_ms = 10"),
        )
        .unwrap();
        let cut = vec![
            json!({"type":"response.output_text.delta","delta":"VISIBLE"}),
            json!({"type":"error","status":502,"error":{"code":"websocket_error"}}),
        ];
        let server =
            mock::Server::start(None, vec![cut.clone(), cut.clone(), cut, mock::answer()]).await;
        deepseek_code_core::data_layout::write_config_file(data.join("config/providers.json"), json!([{
            "id":"fixture","name":"Fixture","base_url":server.base,"api_key":"fixture","api_format":"openai","builtin_id":"openai","enabled":true,
            "models":[{"id":"gpt-5.4","name":"Fixture","api":"openai-responses","enabled":true,"context_window":128000,"max_tokens":4096,"supports_web_search":false}]
        }]).to_string()).unwrap();
        let mut cmd = cli(&data);
        cmd.current_dir(root.path())
            .env("DEEPSEEK_CODE_RESPONSES_TRANSPORT", "auto")
            .args(["--print", "--model", "fixture::gpt-5.4", "hello"]);
        let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
            .await
            .unwrap()
            .unwrap();
        let log = server.log.lock().unwrap();
        assert_eq!(log.sends.len(), retries + 1, "retries={retries}");
        assert!(!out.status.success());
        // Auto transport may fall back to HTTP after repeated socket losses.
        assert!(log.sends[0].socket.is_some());
        for (index, send) in log.sends.iter().enumerate() {
            assert_eq!(send.body["input"].to_string().matches("VISIBLE").count(), index);
        }
    }
}
