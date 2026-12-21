use super::*;
use axum::body::Body;

async fn phases(
    State(mut gate): State<watch::Receiver<u8>>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let messages = body["messages"].as_array().unwrap();
    if !body["tools"]
        .as_array()
        .is_some_and(|tools| !tools.is_empty())
    {
        return stream(json!({"content":"fixture"}), "stop").into_response();
    }
    if messages.iter().any(|message| message["role"] == "tool") {
        gate.wait_for(|step| *step >= 3).await.unwrap();
        return stream(json!({"content":"PHASE_DONE"}), "stop").into_response();
    }
    gate.wait_for(|step| *step >= 1).await.unwrap();
    let body = Body::from_stream(async_stream::stream! {
        let thinking = json!({"choices":[{"index":0,"delta":{"reasoning_content":"checking"}}]});
        yield Ok::<_, std::io::Error>(format!("data: {thinking}\n\n"));
        gate.wait_for(|step| *step >= 2).await.unwrap();
        let call = json!({"index":0,"id":"phase_call","type":"function","function":{
            "name":"Bash", "arguments":json!({"command":"cat phase-input"}).to_string()}});
        let start = json!({"choices":[{"index":0,"delta":{"tool_calls":[call]}}]});
        let end = json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]});
        yield Ok(format!("data: {start}\n\ndata: {end}\n\ndata: [DONE]\n\n"));
    });
    ([("content-type", "text/event-stream")], body).into_response()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activity_phases_follow_real_requests_reasoning_and_foreground_tools() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    std::fs::create_dir(&work).unwrap();
    let pipe = work.join("phase-input");
    assert!(std::process::Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap()
        .success());
    let (release, gate) = watch::channel(0);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    let app = Router::new()
        .route("/v1/chat/completions", post(phases))
        .with_state(gate);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut tty = launch(&temp, &work, &data, 120);
    screen(&mut tty, "prompt", |rows| {
        rows.iter().any(|r| r.trim() == "❯")
    })
    .await;
    tty.submit(PROMPT, false).await;
    for (step, expected) in [
        (0, "sending"),
        (1, "thinking"),
        (2, "executing"),
        (2, "sending"),
    ] {
        release.send(step).unwrap();
        screen(&mut tty, expected, |rows| {
            rows.iter().any(|r| r.contains(&format!("· {expected})")))
        })
        .await;
        if expected == "executing" {
            // Release the foreground tool only after the phase was painted.
            use std::os::unix::fs::OpenOptionsExt;
            let mut writer = std::fs::OpenOptions::new();
            writer.write(true).custom_flags(libc::O_NONBLOCK);
            let deadline = Instant::now() + READY_TIMEOUT;
            loop {
                match writer.open(&pipe) {
                    Ok(mut file) => {
                        std::io::Write::write_all(&mut file, b"fixture\n").unwrap();
                        break;
                    }
                    Err(err)
                        if err.raw_os_error() == Some(libc::ENXIO) && Instant::now() < deadline =>
                    {
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    Err(err) => panic!("opening fixture pipe: {err}"),
                }
            }
        }
    }
    release.send(3).unwrap();
    tty.wait_output(b"PHASE_DONE", true).await;
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_handoff_shows_source_until_cancel_or_completion() {
    use deepseek_code_core::{
        data_layout::write_config_file,
        runtime::{RuntimePaths, SessionStore},
    };
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    std::fs::create_dir(&work).unwrap();
    let paths = RuntimePaths::new(data.clone()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    write_config_file(
        data.join("config/startup-prompts.json"),
        json!({"trusted_folders":[work],"bypass_accepted":true}).to_string(),
    )
    .unwrap();
    write_config_file(data.join("config/providers.json"), json!([{
        "id":"fixture","name":"Local","builtin_id":"openai","api_format":"openai",
        "enabled":true,"base_url":url,"api_key":"fixture","models":[
            {"id":"gpt-known","name":"Source","api":"openai-responses","enabled":true,"context_window":128000,"max_tokens":2048,"supports_web_search":false},
            {"id":"fixture-model","name":"Target","api":"openai-completions","enabled":true,"context_window":128000,"max_tokens":2048,"supports_web_search":false}
        ]
    }]).to_string()).unwrap();
    let (release, gate) = watch::channel(false);
    let app = Router::new()
        .route("/v1/responses/compact", post(|| async {
            Json(json!({"object":"response.compaction","output":[{
                "type":"compaction","id":"cmp","encrypted_content":"opaque"
            }],"usage":{"input_tokens":2000,"output_tokens":100}}))
        }))
        .route("/v1/responses", post(|State(mut gate): State<watch::Receiver<bool>>| async move {
            let _ = gate.wait_for(|v| *v).await;
            let delta = json!({"type":"response.output_text.delta","delta":"Resume the fixture."});
            let done = json!({"type":"response.completed","response":{"id":"r","status":"completed","output":[{
                "type":"message","role":"assistant","content":[{"type":"output_text","text":"Resume the fixture."}]
            }],"usage":{"input_tokens":2000,"output_tokens":5}}});
            ([("content-type", "text/event-stream")], format!("data: {delta}\n\ndata: {done}\n\n"))
        }))
        .route("/v1/chat/completions", post(|headers: axum::http::HeaderMap| async move {
            // The title request can finish during the handoff and repaint the footer.
            let reply = if headers["x-dcl-request-kind"] == "turn" { "HANDOFF_DONE" } else { "Fixture" };
            stream(json!({"content": reply}), "stop")
        }))
        .with_state(gate);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let store = SessionStore::new(paths.open_database().unwrap());
    let id = store.create(&work, "gpt-known", "fixture").unwrap();
    store.append(&id, "user", "Start the fixture.").unwrap();
    store.append(&id, "assistant", "Started.").unwrap();
    let coord = temp.path().join("coord");
    let result = tokio::time::timeout(
        READY_TIMEOUT,
        tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"))
            .env_clear()
            .env("HOME", temp.path())
            .env("PATH", std::env::var_os("PATH").unwrap())
            .current_dir(&work)
            .arg("--data-dir")
            .arg(&data)
            .arg("--coordination-dir")
            .arg(&coord)
            .args([
                "--provider",
                "fixture",
                "--model",
                "gpt-known",
                "--resume",
                &id,
                "--print",
                "/compact",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(result.status.success(), "{result:?}");
    let mut command = Terminal::command_with_permission(
        CommandBuilder::new(env!("CARGO_BIN_EXE_dcl")),
        &work,
        &data,
        &coord,
        true,
        false,
        "bypass",
    );
    command.args(["--resume", &id]);
    let mut tty = Terminal::spawn(command);
    screen(&mut tty, "prompt", |rows| {
        rows.iter().any(|r| r.trim() == "❯")
    })
    .await;
    for cancel in [true, false] {
        submit_idle(&mut tty, "Continue the fixture.").await;
        let rows = screen(&mut tty, "source model handoff", |rows| {
            rows.iter()
                .any(|r| r.contains("Generating summary with gpt-known"))
        })
        .await
        .join("\n");
        for expected in [
            "Preparing model handoff",
            "gpt-known → fixture-model",
            "Esc to cancel",
        ] {
            assert!(rows.contains(expected), "{rows}");
        }
        assert!(!rows.contains("Tip:"), "{rows}");
        if cancel {
            tty.send(b"\x1b");
            screen(&mut tty, "handoff cancelled", |rows| {
                rows.iter().any(|r| r.contains("Model handoff cancelled"))
                    && rows.iter().any(|r| r.trim() == "❯")
            })
            .await;
        }
    }
    release.send(true).unwrap();
    let rows = screen(&mut tty, "target reply", |rows| {
        rows.iter().any(|r| r.contains("HANDOFF_DONE"))
    })
    .await
    .join("\n");
    assert_eq!(rows.matches("Model handoff completed").count(), 1, "{rows}");
    assert!(!rows.contains("Preparing model handoff"), "{rows}");
    server.abort();
}
