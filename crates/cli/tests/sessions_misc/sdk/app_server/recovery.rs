//! Process boundaries matter here: never reuse a loaded thread for a cold read.
use super::*;
use crate::session_export::{decode, stdout};
use deepseek_code_core::db::session_store::{CreateOptions, ProjectSelection, Stores};
use futures::{SinkExt, StreamExt};
use std::os::unix::fs::PermissionsExt;
use tokio::{net::UnixStream, time::timeout};
use tokio_tungstenite::{client_async, tungstenite::Message, WebSocketStream};

fn input(thread: &str, client: &str, text: &str) -> Value {
    json!({"threadId":thread,"clientUserMessageId":client,"input":[{"type":"text","text":text}]})
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn failed_launch_preserves_order_until_manual_retry_once() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Text).await;
    write_provider(root.path(), &server.url);
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app.start_thread(&project(root.path()), json!({})).await;
    let target = json!({"threadId":thread});
    app.close().await;

    // Queue both before subscribing, so the second is present at claim time.
    let exe = crate::replaced_executable::install(root.path());
    let mut app = AppServer::start_from(root.path(), &exe);
    app.initialize().await;
    let mut accepted = Vec::new();
    for text in ["first-07", "second-07"] {
        let added = app
            .call("thread/queue/add", input(&thread, text, text))
            .await;
        assert!(added["queuedSubmission"]["id"].is_string());
        accepted.push(added["queuedSubmission"].clone());
    }
    assert_ne!(accepted[0]["id"], accepted[1]["id"]);
    std::fs::remove_file(exe).unwrap();
    app.call("thread/resume", target.clone()).await;
    let failed = app.until("turn/completed").await;
    let turn = &failed["params"]["turn"];
    assert_eq!(turn["status"], "failed", "{turn}");
    assert!(turn["error"]["message"]
        .as_str()
        .unwrap()
        .to_lowercase()
        .contains("updated or removed"));
    app.close().await;
    assert!(server.fixture.requests.lock().unwrap().is_empty());
    let (_, saved) = Stores::open(&root.path().join("data"))
        .unwrap()
        .open_session(&thread)
        .unwrap()
        .app_queue()
        .unwrap();
    assert_eq!(saved["paused"], true);
    assert_eq!(saved["items"], json!(accepted));

    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let resumed = app.call("thread/resume", target.clone()).await;
    assert_eq!(resumed["thread"]["turns"], json!([]));
    let queue = app.call("thread/queue/list", target.clone()).await;
    assert_eq!(queue["data"], json!(accepted));
    app.call(
        "thread/queue/start",
        json!({"threadId":thread,"queuedSubmissionId":accepted[0]["id"]}),
    )
    .await;
    for text in ["first-07", "second-07"] {
        let done = app.until("turn/completed").await;
        assert_eq!(done["params"]["turn"]["status"], "completed", "{done}");
        let notes = app.take_notes();
        let users = completed(&notes, "userMessage");
        assert_eq!(users.len(), 1);
        assert_eq!(users[0]["clientId"], text);
        assert_eq!(users[0]["content"][0]["text"], text);
    }
    app.close().await;

    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let queue = app.call("thread/queue/list", target.clone()).await;
    assert_eq!(queue["data"], json!([]));
    let history = app.call("thread/resume", target).await;
    let turns = history["thread"]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["items"][0]["content"][0]["text"], "first-07");
    assert_eq!(turns[1]["items"][0]["content"][0]["text"], "second-07");
    app.close().await;
    assert_eq!(server.fixture.requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn mapping_fault_then_two_processes_recover_one_abandoned_claim() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let server = Server::start(false, Mode::Text).await;
    write_provider(root.path(), &server.url);
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let id = app.start_thread(&project(root.path()), json!({})).await;
    let target = json!({"threadId":id});
    let stores = Stores::open(&data).unwrap();
    let session = stores.open_session(&id).unwrap();
    let db = rusqlite::Connection::open(stores.layout().sessions().join(&id).join("session.db"))
        .unwrap();
    db.execute_batch("CREATE TRIGGER fail_mapping BEFORE INSERT ON deepseek_code_peripheral_settings
        WHEN NEW.key GLOB 'app-server.input.*' BEGIN SELECT RAISE(ABORT, 'identity unavailable'); END;").unwrap();
    let added = app
        .call("thread/queue/add", input(&id, "phone", "same-07"))
        .await;
    let submission = &added["queuedSubmission"]["id"];
    let failed = app.until("turn/completed").await;
    assert_eq!(failed["params"]["turn"]["status"], "failed", "{failed}");
    assert_eq!(&failed["params"]["turn"]["id"], submission);
    let item_id = completed(&app.notes, "userMessage")[0]["id"].clone();
    app.close().await;
    assert!(server.fixture.requests.lock().unwrap().is_empty());
    assert!(session
        .read(|r| r.messages())
        .unwrap()
        .iter()
        .all(|m| m.role != "user"));
    db.execute_batch("DROP TRIGGER fail_mapping").unwrap();
    drop(db);
    let (rev, mut queue) = session.app_queue().unwrap();
    assert_eq!(queue["paused"], true);
    assert_eq!(queue["items"], json!([added["queuedSubmission"]]));
    // Exact on-disk boundary after a retry persisted its claim and lost the
    // process (and therefore its file lock) before it could send a frame.
    queue["paused"] = json!(false);
    queue["claim"] = json!({"id":submission,"token":"dead-owner"});
    session.save_app_queue(rev, &queue).unwrap();
    assert!(session.queue_items().unwrap().is_empty());
    let mut a = AppServer::start(root.path());
    let mut b = AppServer::start(root.path());
    tokio::join!(a.initialize(), b.initialize());
    tokio::join!(
        a.call("thread/resume", target.clone()),
        b.call("thread/resume", target.clone())
    );
    let done = tokio::select! {
        note = a.until("turn/completed") => note,
        note = b.until("turn/completed") => note,
    };
    assert_eq!(done["params"]["turn"]["status"], "completed", "{done}");
    assert_eq!(&done["params"]["turn"]["id"], submission);
    tokio::join!(a.close(), b.close());
    assert_eq!(server.fixture.requests.lock().unwrap().len(), 1);
    assert_eq!(session.app_queue().unwrap().1["items"], json!([]));
    let (mut child, path) = listen(root.path(), "reconnect").await;
    for _ in 0..2 {
        let mut peer = Peer::connect(&path).await;
        let resumed = peer.call("thread/resume", target.clone()).await;
        let turns = resumed["thread"]["turns"].as_array().unwrap();
        assert_eq!(turns.len(), 1, "{resumed}");
        assert_eq!(&turns[0]["id"], submission);
        assert_eq!(turns[0]["items"][0]["id"], item_id);
        assert_eq!(turns[0]["items"][0]["clientId"], "phone");
    }
    child.kill().await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn losing_the_server_before_input_commit_reclaims_the_same_submission() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Text).await;
    write_provider(root.path(), &server.url);
    let exe = crate::replaced_executable::install(root.path());
    let mut app = AppServer::start_from(root.path(), &exe);
    app.initialize().await;
    let id = app.start_thread(&project(root.path()), json!({})).await;
    // Only replace this fixture's next worker. Signal after reading the SDK
    // frame, then block until the parent's pipe closes, without touching SQLite.
    let worker = root.path().join("held-worker");
    std::fs::write(
        &worker,
        r#"#!/bin/sh
IFS= read -r frame || exit 1
printf '%s\n' '{"type":"text","delta":"held"}'
IFS= read -r rest
"#,
    )
    .unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::rename(worker, exe).unwrap();
    let added = app
        .call("thread/queue/add", input(&id, "web", "uncommitted-07"))
        .await;
    let submission = &added["queuedSubmission"]["id"];
    let held = app.until("item/agentMessage/delta").await;
    assert_eq!(&held["params"]["turnId"], submission);
    app.child.kill().await.unwrap();
    drop(app);
    let session = Stores::open(&root.path().join("data"))
        .unwrap()
        .open_session(&id)
        .unwrap();
    let (_, saved) = session.app_queue().unwrap();
    assert_eq!(&saved["claim"]["id"], submission);
    assert_eq!(saved["items"], json!([added["queuedSubmission"]]));
    assert!(session.read(|r| r.messages()).unwrap().is_empty());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    app.call("thread/resume", json!({"threadId":id})).await;
    let done = app.until("turn/completed").await;
    assert_eq!(&done["params"]["turn"]["id"], submission);
    assert_eq!(done["params"]["turn"]["status"], "completed", "{done}");
    app.close().await;
    assert_eq!(session.app_queue().unwrap().1["items"], json!([]));
    assert_eq!(server.fixture.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn losing_the_server_after_input_commit_does_not_repeat_the_request() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::HeldText).await;
    let release = ReleaseHeld(server.fixture.release.clone());
    write_provider(root.path(), &server.url);
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let id = app.start_thread(&project(root.path()), json!({})).await;
    let added = app
        .call("thread/queue/add", input(&id, "phone", "committed-07"))
        .await;
    let stores = Stores::open(&root.path().join("data")).unwrap();
    let session = stores.open_session(&id).unwrap();
    // Hold the model response open, so the server cannot have seen a result.
    timeout(Duration::from_secs(30), async {
        while server.fixture.requests.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(session.app_queue().unwrap().1["items"], json!([]));
    app.child.kill().await.unwrap();
    drop(app);
    drop(release);
    timeout(Duration::from_secs(30), async {
        while stores.execution_active_for(&id).unwrap() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let target = json!({"threadId":id});
    let resumed = app.call("thread/resume", target.clone()).await;
    let turns = resumed["thread"]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 1, "{resumed}");
    assert_eq!(turns[0]["id"], added["queuedSubmission"]["id"]);
    assert_eq!(turns[0]["items"][0]["clientId"], "phone");
    assert_eq!(
        app.call("thread/queue/list", target).await["data"],
        json!([])
    );
    app.close().await;
    assert_eq!(server.fixture.requests.lock().unwrap().len(), 1);
}

struct Peer {
    socket: WebSocketStream<UnixStream>,
    next_id: i64,
    notes: Vec<Value>,
}

impl Peer {
    async fn connect(path: &Path) -> Self {
        let socket = UnixStream::connect(path).await.unwrap();
        let (socket, _) = client_async("ws://localhost/", socket).await.unwrap();
        let mut peer = Self {
            socket,
            next_id: 0,
            notes: vec![],
        };
        peer.call(
            "initialize",
            json!({"clientInfo":{"name":"test","version":"0"},"capabilities":{"experimentalApi":true}}),
        )
        .await;
        peer.send(json!({"method":"initialized"})).await;
        peer
    }

    async fn send(&mut self, value: Value) {
        self.socket
            .send(Message::Text(value.to_string()))
            .await
            .unwrap();
    }

    async fn receive(&mut self, matches: impl Fn(&Value) -> bool) -> Value {
        timeout(Duration::from_secs(60), async {
            loop {
                let frame = self.socket.next().await.unwrap().unwrap();
                let msg: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                assert!(msg["error"].is_null(), "{msg}");
                if matches(&msg) {
                    return msg;
                }
                assert!(msg["id"].is_null(), "unexpected RPC: {msg}");
                self.notes.push(msg);
            }
        })
        .await
        .expect("timed out waiting for shared app-server")
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"id":id,"method":method,"params":params}))
            .await;
        self.receive(|msg| msg["id"] == id).await["result"].take()
    }

    async fn done(&mut self, turn: &Value) {
        let done = self.receive(|msg| msg["method"] == "turn/completed").await;
        assert_eq!(done["params"]["turn"]["status"], "completed", "{done}");
        assert_eq!(&done["params"]["turn"]["id"], turn);
    }
}

async fn listen(root: &Path, name: &str) -> (Child, std::path::PathBuf) {
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join(name);
    let mut child = Command::new(env!("CARGO_BIN_EXE_dcl"))
        .arg("--data-dir")
        .arg(root.join("data"))
        .args(["app-server", "--listen"])
        .arg(format!("unix://{}", path.display()))
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    timeout(Duration::from_secs(30), async {
        while !path.exists() {
            assert!(child.try_wait().unwrap().is_none(), "app-server exited");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    (child, path)
}

#[tokio::test]
async fn shared_approval_survives_last_client_disconnect() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::ShellApproval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let (mut child, path) = listen(root.path(), "approval").await;
    let mut peer = Peer::connect(&path).await;
    let started = peer
        .call("thread/start", json!({"cwd":cwd,"permissionMode":"ask"}))
        .await;
    let thread = started["thread"]["id"].as_str().unwrap();
    let turn = peer
        .call("turn/start", input(thread, "phone", "run it"))
        .await;
    let approval = |msg: &Value| msg["method"] == "item/commandExecution/requestApproval";
    let request = peer.receive(approval).await;
    drop(peer);

    let mut peer = Peer::connect(&path).await;
    peer.send(json!({"method":"thread/resume","id":"resume","params":{"threadId":thread}}))
        .await;
    assert_eq!(peer.receive(approval).await, request);
    let resumed = peer.receive(|msg| msg["id"] == "resume").await;
    assert_eq!(
        resumed["result"]["thread"]["status"]["activeFlags"],
        json!(["waitingOnApproval"])
    );
    let file = Path::new(&cwd).join("approval-shell.txt");
    assert!(!file.exists());
    peer.send(json!({"id":request["id"],"result":{"decision":"accept"}}))
        .await;
    peer.done(&turn["turn"]["id"]).await;
    assert_eq!(
        note(&peer.notes, "serverRequest/resolved")["params"]["requestId"],
        request["id"]
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "should-not-run");
    drop(peer);
    child.kill().await.unwrap();
}

#[tokio::test]
async fn native_export_and_delete_include_cold_queue_and_shared_identity() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("data");
    let server = Server::start(false, Mode::Text).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let (mut child, path) = listen(root.path(), "ws").await;
    let mut peer = Peer::connect(&path).await;
    let started = peer.call("thread/start", json!({"cwd":cwd})).await;
    let thread = started["thread"]["id"].as_str().unwrap();
    let target = json!({"threadId":thread});
    Stores::open(&data).unwrap().open_session(thread).unwrap();
    peer.call(
        "thread/metadata/update",
        json!({"threadId":thread,"gitInfo":{"branch":"old-branch-08"}}),
    )
    .await;
    let turn = peer
        .call("turn/start", input(thread, "client-08", "original-08"))
        .await;
    peer.done(&turn["turn"]["id"]).await;
    let user = completed(&peer.notes, "userMessage")[0].clone();
    drop(peer);
    child.kill().await.unwrap();

    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let added = app
        .call(
            "thread/queue/add",
            input(thread, "queued-08", "residual-08"),
        )
        .await;
    let queue = app.call("thread/queue/list", target.clone()).await;
    assert_eq!(queue["data"], json!([added["queuedSubmission"]]));
    app.close().await;

    let archive = stdout(&data, thread).unwrap();
    let rows = decode(&archive).unwrap();
    let queued = added["queuedSubmission"]["id"].as_str().unwrap();
    let setting = |key: &str| -> Value {
        let row = rows
            .iter()
            .find(|row| row["type"] == "local_setting" && row["key"] == key)
            .unwrap_or_else(|| panic!("missing exported setting {key}"));
        serde_json::from_str(row["value"].as_str().unwrap()).unwrap()
    };
    let saved = setting("app-server.queue.v1");
    assert_eq!(saved["items"], queue["data"]);
    assert_eq!(saved["paused"], false);
    assert_eq!(setting("app-server.git.v1")["branch"], "old-branch-08");
    let native = rows
        .iter()
        .find(|row| row["type"] == "message" && row["role"] == "user")
        .unwrap();
    assert!(native["content"].to_string().contains("original-08"));
    let live = turn["turn"]["id"].as_str().unwrap();
    let item = user["id"].as_str().unwrap();
    let key = format!("app-server.input.{}", native["id"].as_str().unwrap());
    assert_eq!(
        setting(&key),
        json!({"turn":live,"id":item,"clientId":"client-08"})
    );

    let stores = Stores::open(&data).unwrap();
    let fork = stores.branch_conversation(thread, None, None).unwrap();
    assert_eq!(
        stores.open_session(&fork).unwrap().app_queue().unwrap(),
        (0, Value::Null)
    );
    let file = root.path().join("backup.jsonl");
    std::fs::write(&file, archive).unwrap();
    // Simulate a restored native snapshot missing only the App Server settings.
    rusqlite::Connection::open(stores.layout().sessions().join(thread).join("session.db"))
        .unwrap()
        .execute(
            "DELETE FROM deepseek_code_peripheral_settings WHERE key GLOB 'app-server.*'",
            [],
        )
        .unwrap();
    let restored = Command::new(env!("CARGO_BIN_EXE_dcl"))
        .arg("--data-dir")
        .arg(&data)
        .args(["sessions", "restore-app-server", thread])
        .arg(&file)
        .output()
        .await
        .unwrap();
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    let mut loaded = AppServer::start(root.path());
    loaded.initialize().await;
    let restored = loaded.call("thread/resume", target.clone()).await;
    assert_eq!(restored["thread"]["turns"][0]["id"], live);
    assert_eq!(restored["thread"]["gitInfo"]["branch"], "old-branch-08");
    assert_eq!(
        loaded.call("thread/queue/list", target.clone()).await["data"],
        queue["data"]
    );
    assert_eq!(
        stores.open_session(thread).unwrap().app_queue().unwrap().1["paused"],
        true
    );
    stores.open_session(thread).unwrap().delete().unwrap();
    for method in ["thread/resume", "thread/read", "thread/queue/start"] {
        assert!(loaded.error(method, target.clone()).await["code"].is_number());
    }
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    for method in ["thread/resume", "thread/queue/list"] {
        let error = app.error(method, target.clone()).await;
        assert!(error["code"].is_number(), "{method}: {error}");
    }
    app.close().await;
    assert!(stores.open_session(thread).is_err());
    stores
        .create(
            thread,
            CreateOptions {
                project: Some(ProjectSelection::Workspace(cwd.into())),
                ..Default::default()
            },
        )
        .unwrap();
    drop(stores);

    assert!(loaded
        .error("thread/queue/add", input(thread, "stale", "residual-08"))
        .await["code"]
        .is_number());
    loaded.close().await;
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let resumed = app.call("thread/resume", target.clone()).await;
    assert_eq!(resumed["thread"]["turns"], json!([]));
    assert_ne!(resumed["thread"]["gitInfo"]["branch"], "old-branch-08");
    assert_eq!(
        app.call("thread/queue/list", target).await["data"],
        json!([])
    );
    app.close().await;
    let clean = json!(decode(&stdout(&data, thread).unwrap()).unwrap()).to_string();
    for marker in [
        "old-branch-08",
        "original-08",
        "residual-08",
        queued,
        "client-08",
        live,
        item,
    ] {
        assert!(!clean.contains(marker), "stale {marker} after ID reuse");
    }
    assert_eq!(server.fixture.requests.lock().unwrap().len(), 1);
}

fn identities<'a>(items: impl Iterator<Item = &'a Value>) -> Vec<Value> {
    items
        .filter(|item| matches!(item["type"].as_str(), Some("userMessage" | "agentMessage")))
        .map(|item| json!([item["type"], item["id"], item["clientId"]]))
        .collect()
}

#[tokio::test]
async fn shared_identical_steer_keeps_both_live_identities_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::ShellApproval).await;
    write_provider(root.path(), &server.url);
    let (mut child, path) = listen(root.path(), "live").await;
    let mut a = Peer::connect(&path).await;
    let mut b = Peer::connect(&path).await;
    let started = a
        .call(
            "thread/start",
            json!({"cwd":project(root.path()),"approvalPolicy":"untrusted"}),
        )
        .await;
    let thread = started["thread"]["id"].as_str().unwrap();
    let target = json!({"threadId":thread});
    b.call("thread/resume", target.clone()).await;
    let turn = a
        .call("turn/start", input(thread, "phone", "same-09"))
        .await;
    let id = &turn["turn"]["id"];
    let approval = |msg: &Value| msg["method"] == "item/commandExecution/requestApproval";
    let request = a.receive(approval).await;
    assert_eq!(b.receive(approval).await, request);
    let mut steer = input(thread, "web", "same-09");
    steer["expectedTurnId"] = id.clone();
    assert_eq!(&b.call("turn/steer", steer).await["turnId"], id);
    a.send(json!({"id":request["id"],"result":{"decision":"accept"}}))
        .await;
    let mut live = Vec::new();
    for peer in [&mut a, &mut b] {
        peer.done(id).await;
        let items = peer
            .notes
            .iter()
            .filter(|n| n["method"] == "item/completed")
            .map(|n| {
                assert_eq!(&n["params"]["turnId"], id);
                &n["params"]["item"]
            });
        live.push(identities(items));
    }
    assert_eq!(live[0], live[1]);
    assert_eq!(live[0].len(), 3);
    assert_eq!(live[0][0][2], "phone");
    assert_eq!(live[0][1][2], "web");
    assert_ne!(live[0][0][1], live[0][1][1]);
    assert_eq!(live[0][2][0], "agentMessage");
    let second = server.fixture.requests.lock().unwrap()[1]["messages"].to_string();
    assert_eq!(second.matches("same-09").count(), 2, "{second}");
    drop((a, b));
    child.kill().await.unwrap();

    let (mut child, path) = listen(root.path(), "cold").await;
    let mut a = Peer::connect(&path).await;
    let mut b = Peer::connect(&path).await;
    for peer in [&mut a, &mut b] {
        let resumed = peer.call("thread/resume", target.clone()).await;
        let turns = resumed["thread"]["turns"].as_array().unwrap();
        assert_eq!(turns.len(), 1, "steer must not start a second turn");
        assert_eq!(&turns[0]["id"], id);
        assert_eq!(
            identities(turns[0]["items"].as_array().unwrap().iter()),
            live[0]
        );
    }
    child.kill().await.unwrap();
}
