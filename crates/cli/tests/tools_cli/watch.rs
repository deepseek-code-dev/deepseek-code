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
    write("old", "example.com", "old");
    f.create(
        "inbox-rule",
        "email",
        &[
            "--filter",
            "example.com",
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
    write("wrong", "notexample.com", "a");
    write("first", "mail.example.com", "b");
    write("dup", "example.com", "b");
    write("second", "example.com", "c");
    f.run(&["pause", "inbox-rule"]).await;
    assert!(!f
        .cmd()
        .args(["emit", "inbox-rule", "--id", "ignored"])
        .output()
        .await
        .unwrap()
        .status
        .success());
    f.run(&["run", "--once"]).await;
    assert!(f.queue().is_empty());
    f.run(&["resume", "inbox-rule"]).await;
    let events = f.run(&["run", "--once"]).await;
    assert_eq!(events[0]["count"], 2, "{events}");
    let items = f.queue();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].mode, QueueMode::NextTurn);
    assert_eq!(items[0].prompt_origin, "scheduled");
    assert_eq!(items[0].content, "FIXED_WATCH_TASK");
    write("again", "example.com", "b");
    f.run(&["run", "--once"]).await;
    assert_eq!(f.run(&["list"]).await[0]["pending"], 0);
    f.run(&["delete", "inbox-rule"]).await;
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
    let status = f.run(&["status", "probe"]).await;
    assert_eq!(status["status"], "completed");
    let history = f.run(&["history", "probe", "--limit", "1"]).await;
    assert_eq!(history, json!([status["last_result"]]));
    assert_eq!(history[0]["session"], f.session);
    for key in [
        "triggered_at",
        "queued_at",
        "started_at",
        "ended_at",
        "elapsed_ms",
        "turn_id",
    ] {
        assert!(!history[0][key].is_null(), "{key}: {history}");
    }
    assert!(!history.to_string().contains("not-a-prompt"));
    assert_eq!(f.run(&["status", "second"]).await["status"], "queued");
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
async fn watch_rejects_aliases_unsafe_env_and_zero_limits() {
    let f = Fixture::new();
    for options in [
        vec!["--source", "email", "--filter", "example"],
        vec![
            "--source",
            "command",
            "--target",
            "prompt.md",
            "--env",
            "TOKEN=not-a-reference",
        ],
        vec![
            "--source",
            "command",
            "--target",
            "prompt.md",
            "--env",
            "PATH=vault://demo/key",
        ],
        vec![
            "--source",
            "email",
            "--filter",
            "example.com",
            "--env",
            "HOST=vault://demo/key",
        ],
        vec!["--source", "webhook", "--env", "TOKEN=vault://demo/key"],
        vec!["--source", "webhook", "--max-per-day", "0"],
        vec!["--source", "webhook", "--pause-after-failures", "0"],
    ] {
        let output = f
            .cmd()
            .args([
                "create",
                "--session",
                &f.session,
                "--prompt-file",
                "prompt.md",
                "--name",
                "invalid",
            ])
            .args(options)
            .output()
            .await
            .unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("not-a-reference"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn watch_pauses_after_source_failures_and_recovers_without_replaying_events() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let exe = f.root.path().join("check");
    super::test_executable::write(&exe, "#!/bin/sh\necho private >&2\nexit 1\n").unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    f.create(
        "probe",
        "command",
        &["--target", "check", "--pause-after-failures", "2"],
    )
    .await;
    for paused in [false, true] {
        let out = f.cmd().args(["run", "--once"]).output().await.unwrap();
        assert!(!out.status.success());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(stderr.contains("watch_paused"), paused, "{stderr}");
        assert!(!stderr.contains("private"));
        let row = f.run(&["status", "probe"]).await;
        assert_eq!(row["paused"], paused);
        assert_eq!(row["status"], "blocked");
    }
    assert_eq!(
        f.run(&["history", "probe"]).await.as_array().unwrap().len(),
        2
    );
    super::test_executable::write(&exe, "#!/bin/sh\necho opaque-event\n").unwrap();
    f.run(&["resume", "probe"]).await;
    for _ in 0..2 {
        f.run(&["run", "--once"]).await;
    }
    assert_eq!(f.queue().len(), 1);
    let history = f.run(&["history", "probe", "--limit", "2"]).await;
    assert_eq!(history[0]["status"], "queued");
    assert_eq!(history[1]["reason"], "source_unavailable");
    assert!(!history.to_string().contains("opaque-event"));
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
