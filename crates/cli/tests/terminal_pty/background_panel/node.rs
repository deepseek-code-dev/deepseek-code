//! Exercise approval and history through the actual interactive worker, not the renderer alone.
use super::*;

const CODE: &str = "const n = 42;\nconsole.log('result', n);";

async fn live_node(Json(body): Json<Value>) -> impl IntoResponse {
    if !body["tools"].is_array() || body.to_string().contains("Name the topic") {
        return stream(json!({"content":"Node fixture"}), "stop");
    }
    let messages = body["messages"].as_array().unwrap();
    let results = messages.iter().filter(|m| m["role"] == "tool").count();
    let (name, input) = match results {
        0 => ("ToolLoad", json!({"names":["Node"]})),
        1 => (
            "Node",
            json!({"description":"Live probe", "code":"console.log('NODE_LIVE_OUTPUT');\nsetTimeout(() => {}, 60000);", "timeout":90000}),
        ),
        _ => return stream(json!({"content":"LIVE_PROBE_READY"}), "stop"),
    };
    stream(
        json!({"tool_calls":[{"index":0,"type":"function","id":format!("live-{results}"),
        "function":{"name":name,"arguments":input.to_string()}}]}),
        "tool_calls",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn node_ui_compact_live_call_moves_to_background_and_keeps_logs() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    let app = Router::new().route("/v1/chat/completions", post(live_node));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for (name, value) in [
        ("settings", json!({"toolDisplay":"compact"})),
        ("startup-prompts", json!({"trusted_folders":[work]})),
    ] {
        deepseek_code_core::data_layout::write_config_file(
            data.join(format!("config/{name}.json")),
            value.to_string(),
        )
        .unwrap();
    }
    let session = uuid::Uuid::new_v4().to_string();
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
        command.args([flag, &session]);
        command.env_remove("NO_COLOR");
        Terminal::spawn_with_columns(command, 80)
    };
    let mut tty = launch("--session-id");
    let idle = |rows: &[String]| rows.iter().rev().take(5).any(|r| r.trim() == "❯");
    screen_at(&mut tty, 80, "prompt", idle).await;
    tty.submit("run live probe", false).await;
    screen_at(&mut tty, 80, "approval", |rows| {
        rows.iter().any(|r| r.contains("2. No"))
    })
    .await;
    tty.send(b"1");
    let running = screen_at(&mut tty, 80, "foreground task", |rows| {
        rows.iter()
            .any(|r| r.contains("Node(Live probe") && r.contains("click to expand"))
            && deepseek_code_core::tools::background_shell::foreground_output(&data, &session)
                .is_ok_and(|output| output.contains("NODE_LIVE_OUTPUT"))
    })
    .await;
    eprintln!("RUNNING\n{}", running.join("\n"));
    tty.send(b"\x0f");
    let inspected = screen_at(&mut tty, 80, "running Node transcript", |rows| {
        rows.iter()
            .any(|r| r.contains("Showing detailed transcript"))
            && rows
                .iter()
                .any(|r| r.contains("setTimeout(() => {}, 60000)"))
            && rows.iter().any(|r| r.trim() == "NODE_LIVE_OUTPUT")
    })
    .await;
    eprintln!("TRANSCRIPT\n{}", inspected.join("\n"));
    tty.send(b"\x0f");
    screen_at(&mut tty, 80, "back to foreground", |rows| {
        rows.iter()
            .any(|r| r.contains("Node(Live probe") && r.contains("click to expand"))
            && !rows
                .iter()
                .any(|r| r.contains("Showing detailed transcript"))
    })
    .await;
    tty.send(b"\x02");
    let ready = screen_at(&mut tty, 80, "background receipt", |rows| {
        idle(rows)
            && rows.iter().any(|r| r.contains("LIVE_PROBE_READY"))
            && rows.iter().any(|r| r.ends_with(COUNT))
            && rows.iter().any(|r| r.contains("1 shell still running"))
    })
    .await;
    eprintln!("BACKGROUND\n{}", ready.join("\n"));
    let record = task_record(&task_db(&data), false);
    let id = record["id"].as_str().unwrap();
    tty.send(b"\x1b[B");
    screen_at(&mut tty, 80, "background panel", |rows| {
        rows.iter()
            .any(|r| r.contains("Live probe") && r.contains("running"))
    })
    .await;
    tty.send(b"\r");
    let detail = screen_at(&mut tty, 80, "Node live output", |rows| {
        rows.iter().any(|r| r.trim() == "NODE_LIVE_OUTPUT")
            && rows.iter().any(|r| r.contains("x to stop"))
    })
    .await;
    eprintln!("TASK\n{}", detail.join("\n"));
    tty.send(b"x");
    screen_at(&mut tty, 80, "stopped", |rows| {
        idle(rows) && rows.iter().any(|r| r.contains("was stopped"))
    })
    .await;
    tty.submit("exit", false).await;
    tty.wait_success_for(READY_TIMEOUT).await;
    let mut resumed = launch("--resume");
    screen_at(&mut resumed, 80, "compact history", |rows| {
        idle(rows) && rows.iter().any(|r| r.contains("Node(Live probe"))
    })
    .await;
    let snapshot = deepseek_code_core::tools::background_shell::display_snapshot(
        &data,
        &session,
        id,
        deepseek_code_core::tools::background_shell::LogWindow::Explicit,
    )
    .unwrap();
    assert_eq!(snapshot["status"], "cancelled");
    assert_eq!(snapshot["stdout"], "NODE_LIVE_OUTPUT\n");
    // The compact history header includes the first line of code, so only
    // count the output printed after this explicit log command's status line.
    let start = resumed.transcript.len();
    resumed.send(format!("\x1b[200~/tasks logs {id}\x1b[201~").as_bytes());
    screen_at(&mut resumed, 80, "log command draft", |rows| {
        rows.iter()
            .any(|r| r.trim() == format!("❯ /tasks logs {id}"))
    })
    .await;
    resumed.send(b"\r");
    let heading = format!("Shell {id} · cancelled");
    resumed
        .wait_output_since(start, heading.as_bytes(), true)
        .await;
    let logs = start
        + resumed.transcript[start..]
            .windows(heading.len())
            .position(|bytes| bytes == heading.as_bytes())
            .unwrap()
        + heading.len();
    resumed
        .wait_output_since(logs, b"NODE_LIVE_OUTPUT", true)
        .await;
    eprintln!(
        "RESTORED LOGS\n{}",
        String::from_utf8_lossy(&resumed.transcript[logs - heading.len()..])
    );
    screen_at(&mut resumed, 80, "after explicit logs", idle).await;
    resumed.submit("exit", false).await;
    resumed.wait_success_for(READY_TIMEOUT).await;
    server.abort();
}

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
