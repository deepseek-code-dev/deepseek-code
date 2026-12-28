use axum::{routing::post, Json, Router};
use deepseek_code_core::{
    runtime::{RuntimePaths, SessionStore},
    services::input_queue::{QueueItem, QueueMode},
};
use serde_json::{json, Value};
use std::{
    fs,
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    time::timeout,
};

struct Fixture {
    root: tempfile::TempDir,
    paths: RuntimePaths,
    session: String,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let session = store
            .create(root.path(), "fixture-model", "fixture")
            .unwrap();
        fs::write(root.path().join("prompt.md"), "FIXED_WATCH_TASK").unwrap();
        Self {
            root,
            paths,
            session,
        }
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dcl"));
        cmd.current_dir(self.root.path())
            .arg("--data-dir")
            .arg(&self.paths.data_dir)
            .arg("watch")
            .env_remove("DEEPSEEK_CODE_DATA_DIR")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        cmd
    }

    async fn run(&self, args: &[&str]) -> Value {
        let output = timeout(Duration::from_secs(60), self.cmd().args(args).output())
            .await
            .unwrap()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {text} {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!text.contains("FIXED_WATCH_TASK"));
        if args[0] == "run" {
            return Value::Array(
                text.lines()
                    .map(|s| serde_json::from_str(s).unwrap())
                    .collect(),
            );
        }
        serde_json::from_str(&text).unwrap()
    }

    async fn create(&self, name: &str, source: &str, extra: &[&str]) {
        let mut args = vec![
            "create",
            "--name",
            name,
            "--session",
            &self.session,
            "--source",
            source,
            "--prompt-file",
            "prompt.md",
            "--merge-seconds",
            "0",
        ];
        args.extend_from_slice(extra);
        self.run(&args).await;
    }

    fn queue(&self) -> Vec<QueueItem> {
        self.paths
            .open_stores()
            .unwrap()
            .open_session(&self.session)
            .unwrap()
            .queue_items()
            .unwrap()
    }
}

#[tokio::test]
async fn maildir_filters_deduplicates_batches_and_never_forwards_mail() {
    let f = Fixture::new();
    let mail = f.root.path().join("inbox");
    for subdir in ["new", "cur"] {
        fs::create_dir_all(mail.join(subdir)).unwrap();
    }
    let write = |name: &str, domain: &str, id: &str| {
        fs::write(mail.join("new").join(name),format!("From: Sender <client@{domain}>\nMessage-ID: <{id}>\nSubject: external\n\nUNTRUSTED BODY")).unwrap();
    };
    write("old", "upwork.com", "old");
    f.create(
        "upwork",
        "email",
        &[
            "--filter",
            "upwork",
            "--maildir",
            "inbox",
            "--mode",
            "next-turn",
        ],
    )
    .await;
    f.run(&["run", "--once"]).await;
    assert!(f.queue().is_empty());
    fs::rename(mail.join("new/old"), mail.join("cur/old")).unwrap();
    write("wrong", "notupwork.com", "a");
    write("first", "mail.upwork.com", "b");
    write("dup", "upwork.com", "b");
    write("second", "upwork.com", "c");
    f.run(&["pause", "upwork"]).await;
    assert!(!f
        .cmd()
        .args(["emit", "upwork", "--id", "ignored"])
        .output()
        .await
        .unwrap()
        .status
        .success());
    f.run(&["run", "--once"]).await;
    assert!(f.queue().is_empty());
    f.run(&["resume", "upwork"]).await;
    let events = f.run(&["run", "--once"]).await;
    assert_eq!(events[0]["count"], 2, "{events}");
    let items = f.queue();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].mode, QueueMode::NextTurn);
    assert_eq!(items[0].prompt_origin, "scheduled");
    assert_eq!(items[0].content, "FIXED_WATCH_TASK");
    write("again", "upwork.com", "b");
    f.run(&["run", "--once"]).await;
    assert_eq!(f.run(&["list"]).await[0]["pending"], 0);
    f.run(&["delete", "upwork"]).await;
    assert_eq!(f.run(&["list"]).await, json!([]));
    assert_eq!(f.queue().len(), 1);
}

#[tokio::test]
async fn closed_session_resumes_only_its_watch_and_reports_the_completed_turn() {
    let f = Fixture::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = json!({"id":"fixture","name":"Fixture","base_url":format!("http://{}",listener.local_addr().unwrap()),"api_key":"fixture","api_format":"openai","enabled":true,"models":[{"id":"fixture-model","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]});
    deepseek_code_core::data_layout::write_config_file(
        f.paths.layout().config_file("providers.json"),
        json!([provider]).to_string(),
    )
    .unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let sent = requests.clone();
    let app = Router::new().route("/v1/chat/completions",post(move |Json(body):Json<Value>| async move {
        sent.lock().unwrap().push(body);
        ([("content-type","text/event-stream")],"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"checked\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    f.create("probe", "webhook", &["--resume-closed"]).await;
    f.create("second", "webhook", &[]).await;
    f.run(&["emit", "second", "--id", "wait-for-user"]).await;
    for expected in [true, false] {
        assert_eq!(
            f.run(&["emit", "probe", "--id", "not-a-prompt"]).await["accepted"],
            expected
        );
    }
    f.run(&["run", "--once"]).await;
    let rows = f.run(&["list"]).await;
    assert_eq!(rows[0]["last_result"]["status"], "completed", "{rows}");
    let items = f.queue();
    assert_eq!(items.len(), 2);
    assert_eq!(
        items[1].state,
        deepseek_code_core::services::input_queue::QueueState::Queued
    );
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let messages = requests[0]["messages"].to_string();
    assert!(messages.contains("FIXED_WATCH_TASK") && !messages.contains("not-a-prompt"));
    server.abort();
}

#[tokio::test]
async fn signed_sources_authenticate_before_persisting_and_host_can_restart() {
    let f = Fixture::new();
    for name in ["github", "webhook", "im"] {
        f.create(
            name,
            name,
            if name == "github" {
                &["--filter", "issues"]
            } else {
                &[]
            },
        )
        .await;
    }
    let mut child = f
        .cmd()
        .args(["run", "--listen", "127.0.0.1:0"])
        .env("DCL_WATCH_SECRET_GITHUB", "fixture")
        .env("DCL_WATCH_SECRET_IM", "fixture")
        .env("DCL_WATCH_SECRET_WEBHOOK", "fixture")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let first = timeout(Duration::from_secs(60), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let addr = serde_json::from_str::<Value>(&first).unwrap()["listening"]
        .as_str()
        .unwrap()
        .to_owned();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let body = r#"{"id":"delivery-1","text":"external"}"#;
    let mac = ring::hmac::sign(
        &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"fixture"),
        body.as_bytes(),
    );
    let sig = format!(
        "sha256={}",
        mac.as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    for name in ["github", "webhook", "im"] {
        let request = || {
            http.post(format!("http://{addr}/watch/{name}"))
                .header("x-hub-signature-256", &sig)
        };
        assert_eq!(
            request().body("changed").send().await.unwrap().status(),
            403
        );
        if name == "github" {
            assert_eq!(
                request()
                    .header("x-github-event", "push")
                    .body(body)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                403
            );
        }
        for code in [202, 200] {
            assert_eq!(
                request()
                    .header("x-github-event", "issues")
                    .body(body)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                code
            );
        }
    }
    child.kill().await.unwrap();
    f.run(&["run", "--once"]).await;
    assert_eq!(f.queue().len(), 3);
    assert!(f.queue().iter().all(|i| i.content == "FIXED_WATCH_TASK"));
}

#[cfg(unix)]
#[tokio::test]
async fn file_command_and_schedule_survive_source_failure() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.create("timer", "schedule", &["--cron", "0 8 * * *"])
        .await;
    f.create(
        "changes",
        "file",
        &["--target", "file.txt", "--mode", "steer"],
    )
    .await;
    let exe = f.root.path().join("check");
    super::test_executable::write(&exe, "#!/bin/sh\nexit 2\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    f.create("probe", "command", &["--target", "check"]).await;
    fs::write(f.root.path().join("file.txt"), "changed").unwrap();
    assert!(!f
        .cmd()
        .args(["run", "--once"])
        .output()
        .await
        .unwrap()
        .status
        .success());
    assert_eq!(f.queue().len(), 1);
    assert_eq!(f.queue()[0].mode, QueueMode::Steer);
    super::test_executable::write(exe, "#!/bin/sh\necho event\n").unwrap();
    f.run(&["run", "--once"]).await;
    assert_eq!(f.queue().len(), 2);
}
