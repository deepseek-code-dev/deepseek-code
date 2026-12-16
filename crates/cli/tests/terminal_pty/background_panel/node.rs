//! Exercise approval and history through the actual interactive worker, not the renderer alone.
use super::*;

const CODE: &str = "const n = 42;\nconsole.log('result', n);";

async fn node_model(Json(body): Json<Value>) -> impl IntoResponse {
    if !body["tools"].is_array() || body.to_string().contains("Name the topic") {
        return stream(json!({"content":"Node fixture"}), "stop");
    }
    let messages = body["messages"].as_array().unwrap();
    if messages
        .iter()
        .any(|m| m["role"] == "user" && m["content"].to_string().contains("finish probe"))
    {
        return stream(json!({"content":"NODE_FIXTURE_DONE"}), "stop");
    }
    let results = if !messages.iter().any(|m| m["role"] == "tool") {
        0
    } else if !messages
        .iter()
        .any(|m| m["role"] == "user" && m["content"].to_string().contains("retry probe"))
    {
        1
    } else if messages
        .iter()
        .any(|m| m["tool_calls"].to_string().contains("Probe 2"))
    {
        3
    } else {
        2
    };
    let (name, input) = if results == 0 {
        ("ToolLoad", json!({"names":["Node"]}))
    } else {
        (
            "Node",
            json!({
                "description":format!("Probe {results}"), "code":CODE, "save_name":"probe.cjs",
                "cwd":".", "env":{"NODE_FIXTURE":"yes"}, "interpreter":"node", "timeout":10000
            }),
        )
    };
    stream(
        json!({"tool_calls":[{"index":0,"type":"function","id":format!("node-{results}"),
        "function":{"name":name,"arguments":input.to_string()}}]}),
        "tool_calls",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn node_ui_asks_again_after_a_single_approval_and_resumes() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    let app = Router::new().route("/v1/chat/completions", post(node_model));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/startup-prompts.json"),
        json!({"trusted_folders":[work]}).to_string(),
    )
    .unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let launch = |flag: &str| {
        let mut command = Terminal::command_with_permission(
            CommandBuilder::new(env!("CARGO_BIN_EXE_dcl")),
            &work,
            &data,
            &temp.path().join("coord"),
            true,
            false,
            "ask",
        );
        command.args([flag, &id]);
        Terminal::spawn(command)
    };
    let mut tty = launch("--session-id");
    screen(&mut tty, "first prompt", |rows| {
        rows.iter().any(|r| r.trim() == "❯")
    })
    .await;
    tty.submit("check Node approvals", false).await;
    let file = work.join("temp/probe.cjs");
    for (step, answer) in [(1, b"2"), (2, b"1"), (3, b"2")] {
        let rows = screen(&mut tty, "Node approval", |rows| {
            rows.iter().any(|r| r.contains("Node code"))
                && rows.iter().any(|r| r.trim() == format!("Probe {step}"))
                && rows.iter().any(|r| r.contains("2. No"))
        })
        .await;
        let text = rows.join("\n");
        eprintln!("APPROVAL {step}\n{text}");
        for field in [
            "const n = 42;",
            "console.log('result', n);",
            "NODE_FIXTURE=yes",
            "Interpreter: node",
            "Timeout: 10000 ms",
            file.to_str().unwrap(),
        ] {
            assert!(text.contains(field), "missing {field}");
        }
        assert!(!text.contains("Allow for Session"));
        if step < 3 {
            assert!(!file.exists());
        } else {
            assert_eq!(std::fs::read_to_string(&file).unwrap(), CODE);
            assert!(text.contains("overwrites the existing file"));
        }
        let offset = tty.transcript.len();
        tty.send(answer);
        if step != 2 {
            // The live editor can still accept queued input after the rejection
            // is painted. Wait for this turn's interruption, not a previous one.
            tty.wait_output_since(offset, b"Interrupted", true).await;
            screen(&mut tty, "rejected and back at the input", |rows| {
                rows.iter().any(|r| r.contains("Rejected"))
                    && rows.iter().rev().take(5).any(|r| r.trim() == "❯")
                    && !rows.iter().any(|r| r.contains("Node code"))
            })
            .await;
            if step == 1 {
                submit_idle(&mut tty, "retry probe").await;
            }
        }
    }
    submit_idle(&mut tty, "finish probe").await;
    screen(&mut tty, "completed turn", |rows| {
        rows.iter().any(|r| r.contains("NODE_FIXTURE_DONE"))
            && rows.iter().rev().take(5).any(|r| r.trim() == "❯")
    })
    .await;
    // Closing the terminal must not lose the earlier approvals or results.
    tty.expect_exit(crate::linux_terminal::Trigger::Close).await;
    let mut resumed = launch("--resume");
    let rows = screen(&mut resumed, "restored Node call", |rows| {
        rows.iter().any(|r| r.contains("Probe 2"))
            && rows.iter().any(|r| r.contains("result 42"))
            && rows.iter().filter(|r| r.contains("Rejected")).count() == 2
            && rows.iter().any(|r| r.trim() == "❯")
    })
    .await;
    eprintln!("RESUMED\n{}", rows.join("\n"));
    submit_idle(&mut resumed, "exit").await;
    resumed.wait_success_for(READY_TIMEOUT).await;
    server.abort();
}
