use super::*;

async fn wait(tty: &mut PtySession, needle: &str) {
    tty.wait_for(
        Duration::from_secs(20),
        needle,
        |rows| rows.iter().any(|row| row.contains(needle)),
        |_| {},
    )
    .await;
}

async fn submit(tty: &mut PtySession, text: &str) {
    // Keep the submit key outside the terminal's unmarked paste burst.
    tty.send(format!("\x1b[200~{text}\x1b[201~").as_bytes());
    tty.wait_for(
        Duration::from_secs(10),
        text,
        |rows| rows.iter().any(|s| s.contains(&format!("❯ {text}"))),
        |_| {},
    )
    .await;
    tty.send(b"\r");
}

#[tokio::test]
async fn messages_cancel_then_delete_and_continue_without_removed_input() {
    let model = MockModel::new(vec!["KEEP_REPLY", "NEXT_REPLY"]);
    let gate = model.release.clone();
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
    wait(&mut tty, "Tip:").await;
    gate.notify_one();
    submit(&mut tty, "REMOVE_THIS_USER_MESSAGE").await;
    // Streaming reply text arrives before the live editor returns to idle.
    wait(&mut tty, "· done").await;
    submit(&mut tty, "/messages").await;
    wait(&mut tty, "Enter to review deletion").await;
    let rows = tty.screen_rows();
    let shortcut = if cfg!(target_os = "macos") {
        "⌃D"
    } else {
        "Ctrl+D"
    };
    assert!(rows
        .windows(3)
        .any(|r| r[0].trim() == "KEEP_REPLY" && r[1].trim().is_empty() && r[2].contains("user ·")));
    assert!(rows
        .windows(3)
        .any(|r| r[0].trim() == "REMOVE_THIS_USER_MESSAGE"
            && r[1].trim().is_empty()
            && r[2].contains(shortcut)));
    tty.send(b"REMOVE_THIS");
    wait(&mut tty, "⌕ REMOVE_THIS").await;
    tty.send(b"\x04");
    wait(&mut tty, "Delete this message?").await;
    assert!(tty
        .screen_rows()
        .join(" ")
        .contains("REMOVE_THIS_USER_MESSAGE"));
    tty.send(b"\r"); // Default action is Cancel.
    tty.wait_for(
        Duration::from_secs(10),
        "idle after cancel",
        |rows| {
            rows.iter().any(|s| s.contains("KEEP_REPLY"))
                && !rows.iter().any(|s| s.contains("Delete this message?"))
        },
        |_| {},
    )
    .await;
    submit(&mut tty, "/messages largest").await;
    wait(&mut tty, "Largest text first").await;
    tty.send(b"\r");
    wait(&mut tty, "Delete this message?").await;
    assert!(tty
        .screen_rows()
        .join(" ")
        .contains("REMOVE_THIS_USER_MESSAGE"));
    tty.send(b"\x1b[B\r");
    wait(&mut tty, "Messages · Message deleted").await;
    let panel = tty.screen_rows().join(" ");
    assert!(panel.contains("Largest text first") && panel.contains("KEEP_REPLY"));
    assert!(!panel.contains("REMOVE_THIS_USER_MESSAGE"));
    tty.send(b"\x1b");
    wait_for_exit(&mut tty).await;
    gate.notify_one();
    submit(&mut tty, "FOLLOW_AFTER_EDIT").await;
    wait(&mut tty, "NEXT_REPLY").await;
    {
        let calls = captured.lock().unwrap();
        let follow = calls
            .iter()
            .find(|s| s.contains("FOLLOW_AFTER_EDIT"))
            .unwrap();
        assert!(follow.contains("KEEP_REPLY"));
        assert!(!follow.contains("REMOVE_THIS_USER_MESSAGE"));
    }
    tty.wait_for(
        Duration::from_secs(10),
        "second turn idle",
        |rows| {
            rows.iter()
                .skip_while(|s| !s.contains("NEXT_REPLY"))
                .any(|s| s.contains("· done"))
                && rows.iter().any(|s| s.trim() == "❯")
        },
        |_| {},
    )
    .await;
    submit(&mut tty, "/messages").await;
    wait(&mut tty, "Enter to review deletion").await;
    tty.send(b"assistant");
    wait(&mut tty, "⌕ assistant").await;
    for message in ["NEXT_REPLY", "KEEP_REPLY"] {
        tty.send(b"\x04");
        wait(&mut tty, "Delete this message?").await;
        assert!(tty.screen_rows().join(" ").contains(message));
        tty.send(b"\x1b[B\r");
        wait(&mut tty, "Messages · Message deleted").await;
        let panel = tty.screen_rows().join(" ");
        assert!(panel.contains("⌕ assistant") && !panel.contains(message));
    }
    wait(&mut tty, "No matches").await;
    tty.send(b"\x04x");
    wait(&mut tty, "⌕ assistantx").await;
    tty.send(b"\x1b");
    wait_for_exit(&mut tty).await;
    server.abort();
}

async fn wait_for_exit(tty: &mut PtySession) {
    tty.wait_for(
        Duration::from_secs(10),
        "closed message list",
        |rows| {
            rows.iter()
                .any(|s| s.contains("Message deleted. Session backup:"))
                && !rows.iter().any(|s| s.contains("Enter to review deletion"))
                && rows.iter().any(|s| s.trim() == "❯")
        },
        |_| {},
    )
    .await;
}
