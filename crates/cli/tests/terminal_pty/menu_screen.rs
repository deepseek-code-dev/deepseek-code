//! Menus that lead to each other share one alternate screen.
use super::linux_terminal::{write_provider, Terminal};
use portable_pty::CommandBuilder;
use std::{fs, time::Duration};

fn count(output: &[u8], text: &[u8]) -> usize {
    output
        .windows(text.len())
        .filter(|bytes| *bytes == text)
        .count()
}

#[tokio::test]
async fn nested_menus_stay_on_one_alternate_screen() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let [data, here] = ["data", "here"].map(|name| root.join(name));
    for directory in [&data, &here] {
        fs::create_dir_all(directory).unwrap();
    }
    write_provider(&data, "http://127.0.0.1:9");
    let command = CommandBuilder::new(env!("CARGO_BIN_EXE_dcl"));
    let command = Terminal::command(command, &here, &data, &root.join("coord"), true, false);
    let mut tty = Terminal::spawn(command);
    tty.wait_output(b"I trust", true).await;
    tty.send(b"\x1b[B");
    tokio::time::sleep(Duration::from_millis(300)).await;
    tty.clear_output();
    tty.send(b"\r");
    tty.wait_output(b"to browse available commands", true).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    tty.submit("/permissions", false).await;
    tty.wait_output(b"to switch", true).await;
    // One tab on and back, then the text field for a new rule, and back.
    for (keys, shown) in [
        (
            b"\x1b[C".as_slice(),
            b"always ask for confirmation".as_slice(),
        ),
        (b"\x1b[D", b"won't ask before"),
        (b"\r", b"Enter to save"),
        (b"\x1b", b"won't ask before"),
    ] {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let start = tty.transcript.len();
        tty.send(keys);
        tty.wait_output_since(start, shown, true).await;
    }
    assert_eq!(count(&tty.transcript, b"\x1b[?1049h"), 1);
    assert_eq!(count(&tty.transcript, b"\x1b[?1049l"), 0);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let start = tty.transcript.len();
    tty.send(b"\x1b");
    tty.wait_output_since(start, b"\x1b[?1049l", true).await;
}
