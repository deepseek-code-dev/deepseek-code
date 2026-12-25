//! `rg`, `dc-read` and `dc-glob` in a system shell read where the session may.
use super::*;

async fn output_of(mode: &str, inherited: &str) -> String {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (data, work, outside) = (root.join("data"), root.join("work"), root.join("outside"));
    for dir in [&work, &outside] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::write(outside.join("run.log"), "outside marker\n").unwrap();
    let out = outside.display();
    let command = format!(
        "rg marker {out}/run.log; dc-read {out}/run.log; dc-glob '*.log' --path {out}; echo end"
    );
    let calls = vec![("Bash", json!({"shell":"bash", "command":command}))];
    let (mock, base, _server) = serve("openai", calls).await;
    let mut command = cli_command(&data, &work, &base, "openai", mode, "fixture");
    // A dcl that was itself started from a session's shell decides for itself.
    command.env("DEEPSEEK_CODE_TOOL_READ_ANYWHERE", inherited);
    command.arg("-C").arg(&work).args([
        "--sandbox",
        "danger-full-access",
        "--allowed-tools",
        "Bash",
        "--",
        "Search the log",
    ]);
    finish(command).await;
    let requests = mock.requests.lock().unwrap();
    let messages = requests.last().unwrap()["messages"].as_array().unwrap();
    let result = messages.iter().rfind(|m| m["role"] == "tool").unwrap();
    result["content"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn system_shell_commands_follow_the_permission_mode() {
    let (open, closed) = tokio::join!(output_of("bypass", "0"), output_of("dontAsk", "1"));
    assert!(!open.contains("outside allowed directories"), "{open}");
    assert_eq!(open.matches("outside marker").count(), 2, "{open}");
    assert!(open.contains("run.log"), "{open}");
    assert!(!closed.contains("outside marker"), "{closed}");
    assert!(closed.contains("outside allowed directories"), "{closed}");
    assert!(closed.contains("end"), "{closed}");
}
