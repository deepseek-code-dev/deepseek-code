#![cfg(target_os = "macos")]

use std::process::Command;

#[tokio::test]
async fn handoff_serving_child_exits_on_sigterm_before_launchd_grace() {
    use std::time::{Duration, Instant};
    use tokio::time::{sleep, timeout};

    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("s");
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"))
        .env_clear()
        .env("HOME", root.path())
        .env("DEEPSEEK_CODE_DATA_DIR", root.path())
        .current_dir(root.path())
        .args(["cua", "helper", "serve", "--socket"])
        .arg(&socket)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    timeout(Duration::from_secs(10), async {
        while !socket.exists() {
            assert!(child.try_wait().unwrap().is_none());
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("child did not bind its private socket");
    let start = Instant::now();
    assert_eq!(
        unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGTERM) },
        0
    );
    timeout(Duration::from_secs(8), child.wait())
        .await
        .unwrap()
        .unwrap();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "serve took {elapsed:?} to exit on SIGTERM"
    );
}

#[test]
fn ensure_help_is_available_without_starting_a_management_command() {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_dcl"))
        .env_clear()
        .env("HOME", dir.path())
        .env("DEEPSEEK_CODE_DATA_DIR", dir.path())
        .current_dir(dir.path())
        .args(["cua", "helper", "--help"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout).unwrap().contains("ensure"));
}

// Each variant exits in managed_target, before any native system adapter,
// local session or default service is used. The only reachable IPC is ours.
#[tokio::test]
async fn unmanaged_cli_returns_one_json_document_and_nonzero_even_in_json_mode() {
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("mock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    for mode in ["custom", "forced", "mismatch"] {
        let mut cli = tokio::process::Command::new(env!("CARGO_BIN_EXE_dcl"));
        cli.env_clear()
            .env("HOME", root.path())
            .env("DEEPSEEK_CODE_DATA_DIR", root.path())
            .current_dir(root.path())
            .kill_on_drop(true);
        match mode {
            "custom" => {
                cli.env("DEEPSEEK_CODE_CUA_SOCKET", &socket);
            }
            "forced" => {
                cli.env("DEEPSEEK_CODE_CUA_FORCE_LOCAL", "1");
            }
            _ => {
                cli.arg("--data-dir").arg(root.path().join("other"));
            }
        }
        cli.args(["--output-format", "json", "cua", "helper", "ensure"]);
        let mock = async {
            if mode != "custom" {
                return;
            }
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            for (method, value) in [
                (
                    "ping",
                    json!({"alive":true,"platform":"macos","pid":123,"socket":socket}),
                ),
                (
                    "dispatch",
                    json!({"ready":true,"via_helper":true,"helper_pid":123,"helper_socket":socket,
                    "accessibility_trusted":true,"screen_recording_granted":true,"screen_locked":false}),
                ),
            ] {
                let req: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                assert_eq!(req["method"], method);
                if method == "dispatch" {
                    assert_eq!(req["tool"], "diagnostics");
                }
                let frame = json!({"ok":true,"value":value});
                write
                    .write_all(format!("{frame}\n").as_bytes())
                    .await
                    .unwrap();
            }
            assert!(lines.next_line().await.unwrap().is_none());
        };
        let (output, ()) = tokio::time::timeout(std::time::Duration::from_secs(8), async {
            tokio::join!(cli.output(), mock)
        })
        .await
        .unwrap();
        let out = output.unwrap();
        assert_eq!(out.status.code(), Some(1));
        let value: Value = serde_json::from_slice(&out.stdout).expect("one JSON object only");
        assert_eq!(value["state"], "unmanaged");
        assert_eq!(value["actions"], json!([]));
        assert_eq!(value["running"], mode == "custom");
        assert!(!root.path().join("Library").exists());
    }
}
