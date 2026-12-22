#![cfg(unix)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const DCLITE: &str = env!("CARGO_BIN_EXE_dclite");

#[test]
fn help_and_version_use_the_installed_command_name() {
    let version = Command::new(DCLITE).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert_eq!(
        version.stdout,
        concat!("dclite ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
    let help = Command::new(DCLITE).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(help.stdout.starts_with(b"dclite "));
}

fn call(name: &str, command: &str) -> Value {
    json!({"finish_reason":"tool_calls", "message":{
        "role":"assistant", "content":null, "reasoning_content":"keep this",
        "tool_calls":[{"type":"function", "id":"test-id", "function":{
            "name":name, "arguments":json!({"command":command}).to_string()
        }}]
    }})
}

fn chat(allow: Option<&str>, replies: &[Value]) -> (Output, Vec<Value>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let mut cli = Command::new(DCLITE);
    cli.env(
        "DCL_LITE_URL",
        format!("http://{}/chat/completions", server.local_addr().unwrap()),
    )
    .env("DCL_LITE_MODEL", "local")
    .env_remove("DCL_LITE_API_KEY")
    .env("DCL_LITE_PARENT_ONLY", "not inherited")
    .args(["-p", "check \"quoted\" text\nnext"])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    if let Some(approval) = allow {
        cli.args(["--allow-command", approval]);
    }
    let mut child = cli.spawn().unwrap();
    let mut requests = vec![];
    let deadline = Instant::now() + Duration::from_secs(8);
    for choice in replies {
        let mut conn = loop {
            if let Ok((conn, _)) = server.accept() {
                break conn;
            }
            assert!(
                child.try_wait().unwrap().is_none(),
                "early exit: {:?}",
                child.wait_with_output()
            );
            assert!(Instant::now() < deadline, "missing request");
            std::thread::sleep(Duration::from_millis(10));
        };
        conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut reader = BufReader::new(&conn);
        let mut len = None;
        for line in reader.by_ref().lines() {
            let line = line.unwrap().to_ascii_lowercase();
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("content-length: ") {
                len = Some(value.parse::<usize>().unwrap());
            }
        }
        let mut bytes = vec![0; len.unwrap()];
        reader.read_exact(&mut bytes).unwrap();
        requests.push(serde_json::from_slice(&bytes).unwrap());
        let body = json!({"choices":[choice]}).to_string();
        write!(
            conn,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    }
    drop(server);
    (child.wait_with_output().unwrap(), requests)
}

#[test]
fn only_bash_and_real_output_reach_the_model() {
    let command = r#"printf '%s' "${DCL_LITE_PARENT_ONLY:-clean}"; exit 4"#;
    let first = call("Bash", command);
    let (result, requests) = chat(
        Some(command),
        &[
            first.clone(),
            json!({"finish_reason":"stop", "message":{"role":"assistant", "content":"done"}}),
        ],
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"done\n");
    for request in &requests {
        assert_eq!(request["tools"].as_array().unwrap().len(), 1);
        assert_eq!(request["tools"][0]["function"]["name"], "Bash");
        assert_eq!(
            request["messages"][0]["content"],
            "check \"quoted\" text\nnext"
        );
    }
    assert_eq!(requests[1]["messages"][1], first["message"]);
    let tool = &requests[1]["messages"][2];
    assert_eq!(tool["role"], "tool");
    assert_eq!(tool["tool_call_id"], "test-id");
    assert_eq!(
        serde_json::from_str::<Value>(tool["content"].as_str().unwrap()).unwrap(),
        json!({"output":"clean", "exit_code":4, "truncated":false})
    );
}

#[test]
fn no_unapproved_unknown_repeated_or_incomplete_calls() {
    let bash = call("Bash", "true");
    let mut cut_off = bash.clone();
    cut_off["finish_reason"] = json!("length");
    for (allow, replies, error) in [
        (None, vec![bash.clone()], "Bash denied"),
        (
            Some("true"),
            vec![call("Bash", "true; false")],
            "does not match",
        ),
        (Some("true"), vec![call("Read", "true")], "Unregistered"),
        (Some("true"), vec![cut_off], "Incomplete"),
        (Some("true"), vec![bash.clone(), bash], "Bash denied"),
        (None, vec![json!(3)], "Missing assistant"),
    ] {
        let (result, _) = chat(allow, &replies);
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(error),
            "{result:?}"
        );
    }
}

#[test]
fn never_send_credentials_over_http() {
    let result = Command::new(DCLITE)
        .env("DCL_LITE_URL", "http://127.0.0.1:1/test")
        .env("DCL_LITE_MODEL", "local")
        .env("DCL_LITE_API_KEY", "test-only")
        .args(["-p", "test"])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Use HTTPS"));
}
