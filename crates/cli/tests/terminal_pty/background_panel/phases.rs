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
