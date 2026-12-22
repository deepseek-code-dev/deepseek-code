use super::*;

#[tokio::test]
async fn large_paste_sends_only_reference_and_surrounding_instructions() {
    let model = MockModel::new(vec!["PASTE_OK"]);
    model.release.notify_one();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let requests = captured.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |body: Json<Value>| {
            requests.lock().unwrap().push(body.0.to_string());
            chat_completions(State(model.clone()), body)
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let data = root.path().join("data");
    std::fs::create_dir_all(&workspace).unwrap();
    write_fixture_config(&data, &workspace, &endpoint);
    let mut tty = PtySession::spawn(&workspace, &data, &[]);
    let timeout = Duration::from_secs(20);
    tty.wait_for(timeout, "ready", |r| r[33].contains('❯'), |_| {})
        .await;
    tty.send(b"analyze_this ");
    tty.wait_for(
        timeout,
        "prefix",
        |r| r[33].contains("analyze_this"),
        |_| {},
    )
    .await;
    let json = format!(r#"{{"input":"DO_NOT_INLINE{}"}}"#, "a".repeat(683_100));
    tty.send(format!("\x1b[200~{json}\x1b[201~ tools_only").as_bytes());
    tty.wait_for(
        timeout,
        "attachment",
        |r| {
            let screen = r.join("");
            screen.contains("Pasted JSON")
                && screen.contains("tools_only")
                && screen.contains("analyze_this")
        },
        |_| {},
    )
    .await;
    assert!(captured.lock().unwrap().is_empty());
    tty.send(b"\r");
    tty.wait_for(
        timeout,
        "reply",
        |r| r.iter().any(|s| s.contains("PASTE_OK")),
        |_| {},
    )
    .await;
    let calls = captured.lock().unwrap();
    assert!(calls.iter().all(|s| !s.contains("DO_NOT_INLINE")));
    assert!(calls.iter().any(|s| s.contains("analyze_this")
        && s.contains("Pasted JSON")
        && s.contains("tools_only")));
    let file = std::fs::read_dir(data.join("data/pasted-text"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read_to_string(file.path()).unwrap(), json);
    server.abort();
}
