//! Ctrl+R searches earlier prompts, at the idle prompt and during a turn.
use super::linux_terminal::{write_provider, Terminal};
use deepseek_code_core::{db::session_store::Stores, runtime::SessionStore};
use portable_pty::CommandBuilder;
use std::{fs, sync::Arc, time::Duration};

async fn press(tty: &mut Terminal, keys: &[u8], shown: &str) {
    tokio::time::sleep(Duration::from_millis(200)).await;
    let start = tty.transcript.len();
    tty.send(keys);
    tty.wait_output_since(start, shown.as_bytes(), true).await;
}

#[tokio::test]
async fn ctrl_r_offers_prompts_of_other_projects_when_idle_and_during_a_turn() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let [data, here, there] = ["data", "here", "there"].map(|name| root.join(name));
    for directory in [&data, &here, &there] {
        fs::create_dir_all(directory).unwrap();
    }
    {
        let stores = Arc::new(Stores::open(&data).unwrap());
        let session = SessionStore::new(stores.clone())
            .create(&there, "fixture", "fixture")
            .unwrap();
        let shard = stores.open_session(&session).unwrap();
        for prompt in ["FARAWAY prompt", "OTHER prompt\nsecond line"] {
            shard.admit_prompt(prompt, None, "typed").unwrap();
        }
        shard.admit_prompt("HIDDEN notice", None, "peer").unwrap();
    }
    // Accepts requests and never answers, so a turn keeps running.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    write_provider(&data, &format!("http://{}", server.local_addr().unwrap()));
    let command = CommandBuilder::new(env!("CARGO_BIN_EXE_dcl"));
    let command = Terminal::command(command, &here, &data, &root.join("coord"), true, false);
    let mut tty = Terminal::spawn_with_columns(command, 130);
    tty.wait_output(b"I trust", true).await;
    tty.send(b"\x1b[B");
    press(&mut tty, b"\r", "to browse available commands").await;

    press(&mut tty, b"draft", "draft").await;
    press(&mut tty, b"\x12", "OTHER prompt second line").await;
    assert!(!String::from_utf8_lossy(&tty.transcript).contains("HIDDEN"));
    // Older, then a scope without them, then back to all sessions.
    press(&mut tty, b"\x1b[A", "\u{276f} just now FARAWAY").await;
    press(&mut tty, b"\x13", "No matching prompts").await;
    press(&mut tty, b"\x13", "this project").await;
    press(&mut tty, b"\x13", "everywhere").await;
    press(&mut tty, b"faraway", "\u{2315} faraway").await;
    // Esc keeps the draft; Enter replaces it without sending anything.
    press(&mut tty, b"\x1b", "draft").await;
    press(&mut tty, b"\x12", "Filter history").await;
    press(&mut tty, b"faraway", "\u{276f} just now FARAWAY").await;
    press(&mut tty, b"\r", "FARAWAY prompt").await;
    server.set_nonblocking(true).unwrap();
    assert!(
        server.accept().is_err(),
        "choosing a prompt must not send it"
    );

    press(&mut tty, b"\r", "sending").await;
    press(&mut tty, b"\x12", "Search prompts").await;
    press(
        &mut tty,
        b"second",
        "\u{276f} just now OTHER prompt second line",
    )
    .await;
    press(&mut tty, b"\r", "second line").await;
}
