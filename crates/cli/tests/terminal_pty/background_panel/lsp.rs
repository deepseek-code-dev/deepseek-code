//! A local model and stdio language server, through the interactive worker.
use super::*;

const SERVER: &str = include_str!("../../../../runtime/tests/fixtures/bridge-lsp.py");

async fn lsp_model(
    State(work): State<std::path::PathBuf>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if !body["tools"].is_array() || body.to_string().contains("Name the topic") {
        return stream(json!({"content":"LSP fixture"}), "stop");
    }
    let replies = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|msg| msg["role"] == "tool")
        .count();
    let (name, input) = match replies {
        0 => ("ToolLoad", json!({"names":["LSP"]})),
        1 => (
            "LSP",
            json!({"operation":"goToDefinition", "filePath":work.join("src/main.rs"),
            "line":2, "character":4, "server":"python3", "args":["-I",work.join("mock_server.py")]}),
        ),
        _ => return stream(json!({"content":"LSP_DONE"}), "stop"),
    };
    stream(
        json!({"tool_calls":[{"index":0,"type":"function","id":format!("lsp-{replies}"),
        "function":{"name":name,"arguments":input.to_string()}}]}),
        "tool_calls",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lsp_definition_title_and_result_survive_resume() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("work");
    std::fs::create_dir_all(work.join("src")).unwrap();
    std::fs::write(
        work.join("src/main.rs"),
        "fn run() {}\nfn main() { run() }\n",
    )
    .unwrap();
    std::fs::write(work.join("mock_server.py"), SERVER).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    let app = Router::new()
        .route("/v1/chat/completions", post(lsp_model))
        .with_state(work.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for (name, value) in [
        ("settings", json!({"toolDisplay":"compact"})),
        (
            "startup-prompts",
            json!({"trusted_folders":[work], "bypass_accepted":true}),
        ),
    ] {
        deepseek_code_core::data_layout::write_config_file(
            data.join(format!("config/{name}.json")),
            value.to_string(),
        )
        .unwrap();
    }
    let session = uuid::Uuid::new_v4().to_string();
    for flag in ["--session-id", "--resume"] {
        let mut command = Terminal::command_with_permission(
            CommandBuilder::new(env!("CARGO_BIN_EXE_dcl")),
            &work,
            &data,
            &temp.path().join("coord"),
            true,
            false,
            "bypass",
        );
        command.args([flag, &session]);
        command.env_remove("NO_COLOR");
        let mut tty = Terminal::spawn_at(command, 40, 120);
        let idle = |rows: &[String]| rows.iter().rev().take(5).any(|row| row.trim() == "❯");
        screen(&mut tty, "prompt", idle).await;
        if flag == "--session-id" {
            tty.submit("inspect the fixture", false).await;
        }
        screen(
            &mut tty,
            "compact definition with project-relative target",
            |rows| {
                idle(rows)
                    && rows.iter().any(|r| r.contains("LSP_DONE"))
                    // Streaming already shows the reply and a queue prompt. Only
                    // the completed turn accepts idle commands like /lsp.
                    && (flag == "--resume" || rows.iter().any(|r| r.contains(" · done ")))
                    && rows.iter().any(|r| {
                        r.contains("LSP(goToDefinition, src/main.rs:2:4)")
                            && r.contains("src/main.rs:1:4")
                    })
            },
        )
        .await;
        tty.send(b"\x0f");
        let detail = screen(&mut tty, "expanded LSP transcript", |rows| {
            rows.iter()
                .any(|r| r.contains("Showing detailed transcript"))
                && rows.iter().any(|r| r.contains("filePath"))
        })
        .await;
        assert!(!detail.join("\n").contains("mock_server.py"));
        tty.send(b"\x0f");
        screen(&mut tty, "back to editor", idle).await;
        if flag == "--session-id" {
            submit_idle(&mut tty, "/lsp status").await;
            // The editor's fixed PTY cursor reply can overwrite the last rows
            // of a long listing. Check the command's own output, not history.
            let start = tty.transcript.len();
            tty.wait_output_since(start, " · idle ".as_bytes(), true)
                .await;
            let status = String::from_utf8_lossy(&tty.transcript[start..]);
            assert!(status.contains("Session worker:"), "{status}");
            assert!(
                status.lines().any(|line| {
                    line.split_once("LSP 1 · pid ")
                        .and_then(|(_, rest)| rest.split_once(" · ready"))
                        .is_some_and(|(pid, _)| pid.parse::<u32>().is_ok())
                }),
                "{status}"
            );
            assert!(!status.contains("mock_server.py"));
            screen(&mut tty, "idle after /lsp status", |rows| {
                idle(rows) && rows.iter().any(|r| r.contains("Session worker:"))
            })
            .await;
        }
        tty.submit("exit", false).await;
        tty.wait_success_for(READY_TIMEOUT).await;
    }
    server.abort();
}
