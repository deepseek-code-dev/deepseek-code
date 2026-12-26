//! Exercise the tty the next shell actually inherits, not just dcl's output.
use super::linux_terminal::{write_provider, Terminal, CURSOR_QUERY, READY_TIMEOUT};
use axum::{routing::post, Json, Router};
use portable_pty::CommandBuilder;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

async fn model(Json(body): Json<Value>) -> ([(&'static str, &'static str); 1], String) {
    let prompt = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .unwrap();
    let text = prompt["content"].to_string();
    if text.contains("selected probe") {
        // Leaves time to select text while the turn runs.
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let answer = if text.contains("selected probe") {
        "SELECTED_OK".to_owned()
    } else if text.contains("next probe") && !text.contains("2;1R") {
        "NEXT_OK".to_owned()
    } else if text.contains("first probe") {
        format!("{}FIRST_OK", "History row.\n\n".repeat(50))
    } else {
        "UNEXPECTED_INPUT".to_owned()
    };
    let chunk = json!({"choices":[{"index":0,"delta":{"content":answer},"finish_reason":null}]});
    let end = json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
    (
        [("content-type", "text/event-stream")],
        format!("data: {chunk}\n\ndata: {end}\n\ndata: [DONE]\n\n"),
    )
}

async fn wait(tty: &mut Terminal, marker: &[u8], reply: bool) {
    let deadline = Instant::now() + READY_TIMEOUT;
    let mut offset = 0;
    loop {
        let bytes = &tty.transcript[offset..];
        if bytes.windows(marker.len()).any(|w| w == marker) {
            return;
        }
        assert!(
            Instant::now() < deadline && !bytes.windows(10).any(|w| w == b"SHELL_GOT="),
            "waiting for {} ({} bytes, {} probes): {}",
            String::from_utf8_lossy(marker),
            tty.transcript.len(),
            tty.transcript
                .windows(CURSOR_QUERY.len())
                .filter(|w| *w == CURSOR_QUERY)
                .count(),
            String::from_utf8_lossy(&tty.transcript[tty.transcript.len().saturating_sub(1600)..])
        );
        let len = tty.transcript.len();
        offset = len.saturating_sub(marker.len().max(10));
        tty.pump(reply);
        if len == tty.transcript.len() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

enum Scenario {
    Late,
    Silent,
    Mouse,
    Selection,
    Exit,
}

async fn session(case: Scenario) {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let work = root.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_provider(&data, &format!("http://{}", listener.local_addr().unwrap()));
    let app = Router::new().route("/v1/chat/completions", post(model));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/startup-prompts.json"),
        json!({"trusted_folders":[work],"bypass_accepted":true}).to_string(),
    )
    .unwrap();
    let mut shell = CommandBuilder::new("/bin/sh");
    shell.args([
        "-c",
        r#"
        "$@"; status=$?
        stty -echo -icanon min 0 time 2
        bytes=$(dd bs=4096 count=1 2>/dev/null | wc -c)
        printf 'SHELL_GOT=%s EXIT=%s\n' "$bytes" "$status"
        test "$status" = 0 && test "$bytes" = 0
    "#,
        "sh",
        env!("CARGO_BIN_EXE_dcl"),
    ]);
    let command = Terminal::command_with_permission(
        shell,
        &work,
        &data,
        &root.path().join("coord"),
        true,
        false,
        "bypass",
    );
    let mut tty = Terminal::spawn_at(command, 40, 120);
    wait(&mut tty, "❯".as_bytes(), true).await;
    tty.submit("first probe", false).await;
    wait(&mut tty, b"FIRST_OK", true).await;
    wait(&mut tty, b"done ", true).await;
    wait(&mut tty, b"| first probe", true).await;
    tty.clear_output();
    match case {
        Scenario::Mouse => {
            let mut flood = b"\x1b[<35;50;7M\x1b[5~\x1b[5~\x1b[5~".to_vec();
            flood.extend(b"\x1b[<35;50;7M\x1b[<35;50;7M\x1b[<35;50;7M\x1b[<64;32;13M".repeat(60));
            tty.send(&flood);
            wait(&mut tty, b"\x1b[?1049h", false).await;
            tty.send(b"\x1b[1;5F");
            wait(&mut tty, b"\x1b[?1049l", false).await;
            tty.send(b"\x0f");
            wait(&mut tty, b"Showing detailed transcript", false).await;
            let start = tty.transcript.len();
            tty.send(b"\x1b[5~\x1b[5~\x1b[6~\x1b");
            tty.wait_output_since(start, b"\x1b[?1049l", false).await;
            tty.send(b"\x1b[<0;12;38M\x1b[<0;12;38m");
        }
        Scenario::Exit => {}
        Scenario::Selection => {
            // Text that stays selected, then a button whose release got lost.
            for mouse in [
                b"\x1b[<0;4;6M\x1b[<32;12;6M\x1b[<0;12;6m".as_slice(),
                b"\x1b[<0;8;6M",
            ] {
                tty.clear_output();
                tty.send(b"selected probe");
                wait(&mut tty, "❯ selected probe".as_bytes(), false).await;
                // Enter right behind the text would count as part of a paste.
                tokio::time::sleep(Duration::from_millis(300)).await;
                tty.send(b"\r");
                tokio::time::sleep(Duration::from_millis(700)).await;
                tty.send(mouse);
                wait(&mut tty, b"SELECTED_OK", false).await;
                // Both may arrive in the same read as the answer.
                let answer = tty
                    .transcript
                    .windows(11)
                    .position(|w| w == b"SELECTED_OK")
                    .unwrap();
                tty.wait_output_since(answer, b"done ", false).await;
                // The idle editor is back once it captures the mouse again.
                tty.wait_output_since(answer, b"\x1b[?1003h", false).await;
            }
            tty.clear_output();
        }
        Scenario::Late | Scenario::Silent => {
            // Native inline reflow invalidates the known cursor row.
            tty.resize(35, 104);
            wait(&mut tty, CURSOR_QUERY, false).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
            if matches!(case, Scenario::Late) {
                tty.send(b"\x1b[2;1R");
            }
        }
    }
    tty.send(b"next probe");
    wait(&mut tty, "❯ next probe".as_bytes(), false).await;
    if matches!(case, Scenario::Late) {
        // A second reflow can ask again once the late CPR was discarded. The
        // stale row 2 must not satisfy this new request and trigger a redraw.
        let start = tty.transcript.len();
        tty.resize(33, 98);
        tty.wait_output_since(start, CURSOR_QUERY, false).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        tty.pump(false);
        assert!(tty.transcript.ends_with(CURSOR_QUERY));
        tty.send(b"\x1b[31;13R");
        tty.wait_output_since(start, "❯ next probe".as_bytes(), false)
            .await;
    }
    tty.send(b"\r");
    wait(&mut tty, b"NEXT_OK", false).await;
    let answer = tty
        .transcript
        .windows(7)
        .position(|w| w == b"NEXT_OK")
        .unwrap();
    tty.wait_output_since(answer, b"done ", false).await;
    let done = tty
        .transcript
        .windows(5)
        .rposition(|w| w == b"done ")
        .unwrap();
    tty.wait_output_since(done, b"\x1b[?1003h", false).await;
    let probes = tty
        .transcript
        .windows(CURSOR_QUERY.len())
        .filter(|w| *w == CURSOR_QUERY)
        .count();
    assert_eq!(
        probes,
        match case {
            Scenario::Late => 2,
            Scenario::Silent => 1,
            Scenario::Mouse | Scenario::Selection | Scenario::Exit => 0,
        }
    );
    tty.clear_output();
    tty.send(b"exit");
    wait(&mut tty, "❯ exit".as_bytes(), false).await;
    // Reports already in flight when Enter ends the editor belong to dcl.
    let mut input = vec![b'\r'];
    input.extend(b"\x1b[<35;50;7M\x1b[<64;32;13M".repeat(120));
    tty.send(&input);
    wait(&mut tty, b"SHELL_GOT=0 EXIT=0", false).await;
    tty.wait_success().await;
    server.abort();
}

#[tokio::test]
async fn three_second_cursor_reply_does_not_end_or_type_into_the_session() {
    session(Scenario::Late).await;
}

#[tokio::test]
async fn missing_cursor_reply_does_not_end_the_session() {
    session(Scenario::Silent).await;
}

#[tokio::test]
async fn page_up_and_mouse_flood_leave_no_reports_for_the_shell() {
    session(Scenario::Mouse).await;
}

#[tokio::test]
async fn exit_discards_queued_reports_before_the_next_shell() {
    session(Scenario::Exit).await;
}

#[tokio::test]
async fn a_text_selection_does_not_keep_a_finished_turn_open() {
    session(Scenario::Selection).await;
}
