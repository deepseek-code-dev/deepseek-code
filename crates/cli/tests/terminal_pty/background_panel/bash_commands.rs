use super::*;

async fn model(Json(body): Json<Value>) -> impl IntoResponse {
    if !body["tools"].is_array() || body.to_string().contains("Name the topic") {
        return stream(json!({"content":"Batch fixture"}), "stop");
    }
    if let Some(result) = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
    {
        let result = result["content"].to_string();
        let label = if result.contains("BATCH_OK") && result.contains("[command 2 failed]") {
            "BATCH_DONE"
        } else {
            "BATCH_NOT_DELIVERED"
        };
        return stream(json!({"content":label}), "stop");
    }
    let args = json!({"commands":[{"command":"echo BATCH_OK"},{"command":"false","cwd":"sub"}]});
    stream(
        json!({"tool_calls":[{"index":0,"type":"function","id":"batch-1",
        "function":{"name":"Bash","arguments":args.to_string()}}]}),
        "tool_calls",
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bash_commands_show_ordered_exit_status_in_terminal() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("work");
    std::fs::create_dir_all(work.join("sub")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    let app = Router::new().route("/v1/chat/completions", post(model));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/settings.json"),
        json!({"toolDisplay":"default"}).to_string(),
    )
    .unwrap();
    let mut tty = launch(&temp, &work, &data, 120);
    screen(&mut tty, "prompt", |rows| {
        rows.iter().any(|r| r.trim() == "❯")
    })
    .await;
    tty.submit("batch fixture", false).await;
    let rows = screen(&mut tty, "batch response", |rows| {
        rows.iter()
            .any(|r| r.contains("BATCH_DONE") || r.contains("BATCH_NOT_DELIVERED"))
    })
    .await
    .join("\n");
    assert!(
        rows.contains("BATCH_DONE") && rows.contains("#1 exit 0") && rows.contains("#2 exit 1"),
        "{rows}"
    );
    server.abort();
}
