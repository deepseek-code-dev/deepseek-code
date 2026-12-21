use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_effort_switch_updates_idle_and_live_footers_before_first_reply() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    std::fs::create_dir(&work).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let models = ["fixture-model", "mimo-v2.6-pro", "no-reasoning"].map(|id| {
        json!({"id":id,"name":id,"enabled":true,"api":"openai-responses",
            "supports_streaming":true,"supports_tools":true,"reasoning":id != "no-reasoning"})
    });
    let config = json!({"providers":[{
        "id":"fixture","name":"Fixture","provider_type":"openai","enabled":true,
        "is_default":true,"settings":{"builtinId":"opencode-go"},"supports_web_search":false,
        "base_url":format!("http://{}/v1", listener.local_addr().unwrap()),
        "api_key":"fixture-only","models":models
    }]});
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/config.json"),
        config.to_string(),
    )
    .unwrap();
    let (release, gate) = watch::channel(false);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().route(
        "/v1/responses",
        post(move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
            let tx = tx.clone();
            let mut gate = gate.clone();
            async move {
                if headers["x-dcl-request-kind"] == "turn" {
                    tx.send(body).unwrap();
                    let _ = gate.wait_for(|v| *v).await;
                }
                let delta = json!({"type":"response.output_text.delta","delta":"EFFORT_DONE"});
                let done = json!({"type":"response.completed","response":{"id":"r","status":"completed","output":[{
                    "type":"message","role":"assistant","content":[{"type":"output_text","text":"EFFORT_DONE"}]
                }],"usage":{"input_tokens":2000,"output_tokens":5}}});
                ([("content-type", "text/event-stream")], format!("data: {delta}\n\ndata: {done}\n\n"))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut tty = launch(&temp, &work, &data, 120);
    screen(&mut tty, "prompt", |rows| {
        rows.iter().any(|r| r.trim() == "❯")
    })
    .await;
    submit_idle(&mut tty, "/effort xhigh").await;
    let source = |rows: &[String]| {
        rows.iter()
            .any(|r| r.contains("bypass | fixture-model [xhigh]"))
    };
    screen(&mut tty, "initial preference", source).await;
    submit_idle(&mut tty, "/model").await;
    screen(&mut tty, "model-specific choices", |rows| {
        rows.iter()
            .any(|r| r.contains("fixture:mimo-v2.6-pro(high)"))
            && rows
                .iter()
                .any(|r| r.trim_end().ends_with("fixture:no-reasoning"))
    })
    .await;
    tty.send(b"\x1b[200~mimo\x1b[201~");
    screen(&mut tty, "filtered picker", |rows| {
        rows.iter()
            .any(|r| r.contains("fixture:mimo-v2.6-pro(high)"))
            && !rows.iter().any(|r| r.contains("fixture:fixture-model"))
    })
    .await;
    tty.send(b"\r");
    let target = |rows: &[String]| {
        rows.iter()
            .any(|r| r.contains("bypass | mimo-v2.6-pro [high]"))
    };
    let rows = screen(&mut tty, "immediate idle footer", target).await;
    assert!(rows
        .iter()
        .any(|r| r.contains("does not support xhigh effort; using high.")));
    submit_idle(&mut tty, "Check effort").await;
    let request = tokio::time::timeout(READY_TIMEOUT, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request["model"], "mimo-v2.6-pro");
    assert_eq!(request["reasoning"]["effort"], "high");
    screen(&mut tty, "live footer", |rows| {
        target(rows) && rows.iter().any(|r| r.contains("· sending)"))
    })
    .await;
    release.send(true).unwrap();
    // The live editor accepts drafts too, but rejects /model until the turn is done.
    screen(&mut tty, "idle after reply", |rows| {
        rows.iter().any(|r| r.contains("EFFORT_DONE"))
            && rows
                .iter()
                .position(|r| r.contains(" · done "))
                .is_some_and(|i| target(&rows[i + 1..]))
            && rows.iter().rev().take(5).any(|r| r.trim() == "❯")
    })
    .await;
    submit_idle(&mut tty, "/model no-reasoning").await;
    screen(&mut tty, "disabled reasoning", |rows| {
        rows.iter().any(|r| r.contains("bypass | no-reasoning |"))
    })
    .await;
    submit_idle(&mut tty, "/model fixture-model").await;
    screen(&mut tty, "restored preference", source).await;
    server.abort();
}
