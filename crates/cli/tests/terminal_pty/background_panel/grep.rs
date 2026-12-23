use super::*;

async fn grep_model(Json(body): Json<Value>) -> impl IntoResponse {
    if !body["tools"].is_array() || body.to_string().contains("Name the topic") {
        return stream(json!({"content":"Search fixture"}), "stop");
    }
    if body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["role"] == "tool")
    {
        return stream(json!({"content":"SEARCH_DONE"}), "stop");
    }
    let args = json!({"pattern":"MATCH_", "output_mode":"content", "glob":"*.rs"});
    stream(
        json!({"tool_calls":[{"index":0,"type":"function","id":"grep-1",
        "function":{"name":"Grep","arguments":args.to_string()}}]}),
        "tool_calls",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grep_search_preview_shows_one_path_in_terminal() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("example.rs"), "MATCH_A\nMATCH_B\nMATCH_C\n").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    let app = Router::new().route("/v1/chat/completions", post(grep_model));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for (name, value) in [
        ("settings", json!({"toolDisplay":"default"})),
        ("startup-prompts", json!({"trusted_folders":[work]})),
    ] {
        deepseek_code_core::data_layout::write_config_file(
            data.join(format!("config/{name}.json")),
            value.to_string(),
        )
        .unwrap();
    }
    let command = Terminal::command_with_permission(
        CommandBuilder::new(env!("CARGO_BIN_EXE_dcl")),
        &work,
        &data,
        &temp.path().join("coord"),
        true,
        false,
        "ask",
    );
    let mut tty = Terminal::spawn_at(command, 40, 120);
    screen(&mut tty, "prompt", |rows| {
        rows.iter().any(|r| r.trim() == "❯")
    })
    .await;
    tty.submit("search fixture", false).await;
    let rows = screen(&mut tty, "grouped hits", |rows| {
        rows.iter().any(|r| r.contains("SEARCH_DONE"))
            && rows.iter().any(|r| r.contains("3:MATCH_C"))
    })
    .await
    .join("\n");
    assert_eq!(rows.matches("example.rs").count(), 1, "{rows}");
    assert!(
        rows.contains("1:MATCH_A") && rows.contains("2:MATCH_B"),
        "{rows}"
    );
    server.abort();
}
