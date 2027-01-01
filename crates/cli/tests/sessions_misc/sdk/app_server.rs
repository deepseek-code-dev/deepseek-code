//! `dcl app-server` end to end: a real server process speaking the Codex
//! app-server protocol, whose turns run against a local model server.
//! Covers streamed items, approvals, interruption, the thread catalog,
//! history reads and resuming after a restart.
use super::acp::{project, write_provider};
use super::*;

#[cfg(unix)]
#[path = "app_server/recovery.rs"]
mod recovery;

struct AppServer {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    next_id: i64,
    /// Notifications received since the last `take_notes`.
    notes: Vec<Value>,
}

impl AppServer {
    fn start(root: &Path) -> Self {
        Self::start_from(root, Path::new(env!("CARGO_BIN_EXE_dcl")))
    }

    fn start_from(root: &Path, exe: &Path) -> Self {
        let mut child = Command::new(exe)
            .args([
                "--data-dir",
                root.join("data").to_str().unwrap(),
                "app-server",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        Self {
            child,
            input,
            output,
            next_id: 0,
            notes: Vec::new(),
        }
    }

    async fn send(&mut self, value: Value) {
        self.input
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
        self.input.flush().await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> i64 {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"id":id,"method":method,"params":params}))
            .await;
        id
    }

    /// The next response or server request; notifications are collected.
    async fn message(&mut self) -> Value {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let line = self
                    .output
                    .next_line()
                    .await
                    .unwrap()
                    .expect("dcl app-server exited");
                let message: Value = serde_json::from_str(&line).unwrap();
                assert!(
                    message.get("jsonrpc").is_none(),
                    "Codex messages carry no jsonrpc field: {message}"
                );
                if message.get("id").is_none() {
                    self.notes.push(message);
                } else {
                    return message;
                }
            }
        })
        .await
        .expect("timed out waiting for an app-server message")
    }

    async fn response(&mut self, id: i64) -> Value {
        let message = self.message().await;
        assert_eq!(message["id"], id, "unexpected message: {message}");
        assert!(message.get("error").is_none(), "{message}");
        message["result"].clone()
    }

    async fn error(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        let message = self.message().await;
        assert_eq!(message["id"], id, "unexpected message: {message}");
        message["error"].clone()
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        self.response(id).await
    }

    /// Collects notifications until one with `method` arrives.
    async fn until(&mut self, method: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                if let Some(note) = self.notes.iter().find(|note| note["method"] == method) {
                    return note.clone();
                }
                let line = self
                    .output
                    .next_line()
                    .await
                    .unwrap()
                    .expect("dcl app-server exited");
                let message: Value = serde_json::from_str(&line).unwrap();
                assert!(
                    message.get("id").is_none(),
                    "unexpected request or response: {message}"
                );
                self.notes.push(message);
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {method}"))
    }

    fn take_notes(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.notes)
    }

    async fn initialize(&mut self) -> Value {
        let result = self
            .call("initialize", json!({"clientInfo":{"name":"test","title":null,"version":"0"},"capabilities":{"experimentalApi":true}}))
            .await;
        self.send(json!({"method":"initialized"})).await;
        result
    }

    async fn start_thread(&mut self, cwd: &str, extra: Value) -> String {
        let mut params = json!({"cwd": cwd});
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap_or_default());
        let started = self.call("thread/start", params).await;
        started["thread"]["id"].as_str().unwrap().to_owned()
    }

    /// Starts a turn and returns its id; the turn keeps running.
    async fn start_turn(&mut self, thread: &str, text: &str) -> String {
        let result = self
            .call(
                "turn/start",
                json!({"threadId":thread,"input":[{"type":"text","text":text,"text_elements":[]}]}),
            )
            .await;
        assert_eq!(result["turn"]["status"], "inProgress", "{result}");
        result["turn"]["id"].as_str().unwrap().to_owned()
    }

    /// Runs a turn to completion and returns its notifications.
    async fn turn(&mut self, thread: &str, text: &str) -> Vec<Value> {
        self.start_turn(thread, text).await;
        self.until("turn/completed").await;
        self.take_notes()
    }

    async fn close(mut self) {
        drop(self.input);
        let status = tokio::time::timeout(Duration::from_secs(30), self.child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success(), "{status}");
    }
}

/// Completed items of one type.
fn completed<'a>(notes: &'a [Value], kind: &str) -> Vec<&'a Value> {
    notes
        .iter()
        .filter(|note| note["method"] == "item/completed" && note["params"]["item"]["type"] == kind)
        .map(|note| &note["params"]["item"])
        .collect()
}

fn agent_text(notes: &[Value]) -> String {
    completed(notes, "agentMessage")
        .iter()
        .map(|item| item["text"].as_str().unwrap())
        .collect()
}

fn note<'a>(notes: &'a [Value], method: &str) -> &'a Value {
    notes
        .iter()
        .find(|note| note["method"] == method)
        .unwrap_or_else(|| panic!("no {method} in {notes:?}"))
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn replaced_executable_before_first_turn_and_removal_without_replacement() {
    use crate::replaced_executable::{inode, install};
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Text).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let exe = install(root.path());
    let mut app = AppServer::start_from(root.path(), &exe);
    app.initialize().await;
    let thread = app.start_thread(&cwd, json!({})).await;
    install(root.path());
    let notes = app.turn(&thread, "after update").await;
    let done = &note(&notes, "turn/completed")["params"]["turn"];
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(agent_text(&notes), "reply-1");
    let child = children(&app)[0];
    assert_eq!(inode(format!("/proc/{child}/exe")), inode(&exe));

    std::fs::remove_file(&exe).unwrap();
    let other = app.start_thread(&cwd, json!({})).await;
    let notes = app.turn(&other, "cannot start").await;
    let failed = &note(&notes, "turn/completed")["params"]["turn"];
    assert_eq!(failed["status"], "failed", "{failed}");
    let error = failed["error"]["message"].as_str().unwrap().to_lowercase();
    assert!(
        error.contains("dcl was updated or removed") && error.contains("restart the host"),
        "{error}"
    );
    // The other session's launch failure must not evict the live child.
    assert_eq!(
        agent_text(&app.turn(&thread, "still connected").await),
        "reply-2"
    );
    assert_eq!(children(&app), [child]);
    app.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn replaced_executable_during_approval_preserves_steer_and_resume() {
    use crate::replaced_executable::install;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::ShellApproval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start_from(root.path(), &install(root.path()));
    app.initialize().await;
    let thread = app
        .start_thread(&cwd, json!({"approvalPolicy":"untrusted"}))
        .await;
    let turn = app.start_turn(&thread, "before update").await;
    let approval = app.message().await;
    assert_eq!(approval["method"], "item/commandExecution/requestApproval");
    let first = children(&app);
    install(root.path());
    let steer = app
        .call(
            "turn/steer",
            json!({"threadId":thread,"expectedTurnId":turn,
                "input":[{"type":"text","text":"A1-steered"}]}),
        )
        .await;
    assert_eq!(steer["turnId"], turn);
    app.send(json!({"id":approval["id"],"result":{"decision":"accept"}}))
        .await;
    let done = app.until("turn/completed").await;
    assert_eq!(done["params"]["turn"]["status"], "completed", "{done}");
    assert_eq!(agent_text(&app.take_notes()), "reply-2");
    assert!(server.fixture.requests.lock().unwrap()[1]["messages"]
        .to_string()
        .contains("A1-steered"));

    let resumed = app.call("thread/resume", json!({"threadId":thread})).await;
    assert_eq!(resumed["thread"]["id"], thread);
    assert!(resumed["thread"]["turns"].to_string().contains("reply-2"));
    // An effort change forces --resume in a fresh process, not just a warm turn.
    app.call(
        "turn/start",
        json!({"threadId":thread,"effort":"high",
            "input":[{"type":"text","text":"after update"}]}),
    )
    .await;
    let done = app.until("turn/completed").await;
    assert_eq!(done["params"]["turn"]["status"], "completed", "{done}");
    assert_ne!(children(&app), first);
    assert_eq!(agent_text(&app.take_notes()), "reply-3");
    let history = server.fixture.requests.lock().unwrap()[2]["messages"].to_string();
    for marker in ["before update", "A1-steered", "reply-2", "after update"] {
        assert_eq!(history.matches(marker).count(), 1, "{marker}");
    }
    app.close().await;
}

#[tokio::test]
async fn app_server_loads_local_images_and_persists_thread_edits() {
    use base64::Engine as _;
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Text).await;
    super::acp::write_provider_with_vision(root.path(), &server.url, true);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app.start_thread(&cwd, json!({})).await;
    let png = super::protocol_golden::PNG;
    let path = root.path().join("sample.png");
    let pixels = base64::engine::general_purpose::STANDARD
        .decode(png)
        .unwrap();
    std::fs::write(&path, pixels).unwrap();
    app.call(
        "turn/start",
        json!({"threadId":thread,"input":[
            {"type":"text","text":"see"},{"type":"localImage","path":path}
        ]}),
    )
    .await;
    let done = app.until("turn/completed").await;
    assert_eq!(done["params"]["turn"]["status"], "completed", "{done}");
    assert!(server.fixture.requests.lock().unwrap()[0]["messages"]
        .to_string()
        .contains(png));
    app.call(
        "thread/name/set",
        json!({"threadId":thread,"name":"renamed"}),
    )
    .await;
    app.close().await;

    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let saved = app.call("thread/read", json!({"threadId":thread})).await;
    assert_eq!(saved["thread"]["name"], "renamed");
    let fork = app.call("thread/fork", json!({"threadId":thread})).await;
    assert_eq!(fork["thread"]["forkedFromId"], thread);
    assert_ne!(fork["thread"]["id"], thread);
    let target = json!({"threadId":fork["thread"]["id"]});
    app.call("thread/archive", target.clone()).await;
    let archived = app.call("thread/list", json!({"archived":true})).await;
    assert_eq!(archived["data"][0]["id"], target["threadId"]);
    let restored = app.call("thread/unarchive", target.clone()).await;
    assert_eq!(restored["thread"]["id"], target["threadId"]);
    app.close().await;
}

#[tokio::test]
async fn app_server_rejects_the_entire_turn_for_bad_images() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Text).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app.start_thread(&cwd, json!({})).await;
    let bad = root.path().join("not-an-image.bmp");
    std::fs::write(&bad, "not pixels").unwrap();
    for image in [
        json!({"type":"localImage","path":root.path().join("missing.png")}),
        json!({"type":"localImage","path":bad}),
        json!({"type":"image","url":"https://example.invalid/file.jpg"}),
        json!({"type":"image","url":"data:image/png;base64,broken"}),
    ] {
        let error = app
            .error(
                "turn/start",
                json!({"threadId":thread,"input":[
                    {"type":"text","text":"must not submit"}, image
                ]}),
            )
            .await;
        assert_eq!(error["code"], -32600, "{image}: {error}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .to_lowercase()
                .contains("image"),
            "{error}"
        );
    }
    assert_eq!(agent_text(&app.turn(&thread, "accepted").await), "reply-1");
    app.close().await;
}

#[tokio::test]
async fn app_server_threads_stream_list_and_resume_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Text).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());

    let mut app = AppServer::start(root.path());
    let init = app.initialize().await;
    assert!(
        init["userAgent"]
            .as_str()
            .unwrap()
            .starts_with("deepseek-code/"),
        "{init}"
    );
    let account = app
        .call("account/read", json!({"refreshToken":false}))
        .await;
    assert_eq!(
        account,
        json!({"account":null,"userId":null,"requiresOpenaiAuth":false})
    );
    let models = app
        .call("model/list", json!({"limit":100,"includeHidden":false}))
        .await;
    assert_eq!(
        models["data"][0]["id"], "fixture-provider::fixture",
        "{models}"
    );
    assert_eq!(models["data"][0]["isDefault"], true);
    // A workspace the client creates must still accept new sessions.
    let created = app
        .call(
            "project/create",
            json!({"name":"fixture","roots":[{"path":cwd}],"idempotencyKey":"fixture-project-0001"}),
        )
        .await;
    // Project roots and listed sessions use ordinary Windows paths.
    let display_cwd = deepseek_code_core::fs::display_paths(&cwd);
    let project_roots = json!([{"path":display_cwd}]);
    assert_eq!(created["project"]["roots"], project_roots, "{created}");
    let again = app
        .call(
            "project/create",
            json!({"name":"fixture","roots":[{"path":cwd}],"idempotencyKey":"fixture-project-0002"}),
        )
        .await;
    assert_eq!(again["project"]["id"], created["project"]["id"]);

    let thread = app
        .start_thread(
            &cwd,
            json!({"approvalPolicy":"on-request","sandbox":"workspace-write"}),
        )
        .await;
    let started = note(&app.take_notes(), "thread/started").clone();
    assert_eq!(started["params"]["thread"]["id"], thread);
    // Before the first turn the thread is empty, not missing.
    let empty = app
        .call(
            "thread/read",
            json!({"threadId":thread,"includeTurns":true}),
        )
        .await;
    assert_eq!(empty["thread"]["turns"], json!([]));

    let notes = app.turn(&thread, "first question").await;
    assert_eq!(agent_text(&notes), "reply-1");
    let user = completed(&notes, "userMessage");
    assert_eq!(user[0]["content"][0]["text"], "first question");
    assert!(
        notes
            .iter()
            .any(|n| n["method"] == "item/agentMessage/delta"),
        "{notes:?}"
    );
    assert_eq!(
        note(&notes, "turn/completed")["params"]["turn"]["status"],
        "completed"
    );
    let statuses: Vec<_> = notes
        .iter()
        .filter(|n| n["method"] == "thread/status/changed")
        .map(|n| n["params"]["status"]["type"].clone())
        .collect();
    assert_eq!(statuses, ["active", "idle"]);

    assert_eq!(
        agent_text(&app.turn(&thread, "second question").await),
        "reply-2"
    );
    let second = server.fixture.requests.lock().unwrap()[1].to_string();
    assert!(
        second.contains("first question") && second.contains("reply-1"),
        "{second}"
    );

    let listed = app
        .call(
            "thread/list",
            json!({"limit":100,"sortKey":"updated_at","sortDirection":"desc","archived":false}),
        )
        .await;
    let data = listed["data"].as_array().unwrap();
    assert_eq!(data.len(), 1, "{listed}");
    assert_eq!(data[0]["id"], thread);
    assert_eq!(data[0]["cwd"], display_cwd.as_ref());
    assert_eq!(data[0]["status"]["type"], "idle");
    let projects = app.call("project/list", json!({"limit":100})).await;
    assert_eq!(projects["data"][0]["roots"], project_roots, "{projects}");

    let history = app
        .call(
            "thread/turns/list",
            json!({"threadId":thread,"limit":100,"sortDirection":"asc","itemsView":"full"}),
        )
        .await;
    let turns = history["data"].as_array().unwrap();
    assert_eq!(turns.len(), 2, "{history}");
    assert_eq!(turns[0]["itemsView"], "full");
    assert_eq!(turns[0]["items"][0]["content"][0]["text"], "first question");
    assert_eq!(
        turns[1]["items"].as_array().unwrap().last().unwrap()["text"],
        "reply-2"
    );
    app.close().await;

    // A new server process resumes the saved thread.
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let listed = app.call("thread/list", json!({})).await;
    assert_eq!(listed["data"][0]["status"]["type"], "notLoaded");
    let resumed = app.call("thread/resume", json!({"threadId":thread,"cwd":cwd,"approvalPolicy":"on-request","sandbox":"workspace-write","excludeTurns":true})).await;
    assert_eq!(resumed["thread"]["id"], thread);
    assert_eq!(resumed["thread"]["turns"], json!([]));
    assert_eq!(resumed["sandbox"]["type"], "workspaceWrite");
    assert_eq!(
        agent_text(&app.turn(&thread, "third question").await),
        "reply-3"
    );
    let third = server.fixture.requests.lock().unwrap()[2].to_string();
    assert!(
        third.contains("second question") && third.contains("reply-2"),
        "{third}"
    );

    let missing = app
        .error(
            "thread/read",
            json!({"threadId":"00000000-0000-4000-8000-000000000000"}),
        )
        .await;
    assert!(
        missing["message"].as_str().unwrap().contains("not found"),
        "{missing}"
    );
    app.close().await;
}

/// Clients wait for `thread/closed` after unsubscribing and refuse to use the
/// thread until it arrives.
#[tokio::test]
async fn app_server_closes_an_unsubscribed_thread_and_keeps_its_settings() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::ShellApproval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let unknown = json!({"threadId":"00000000-0000-4000-8000-000000000000"});
    let status = app.call("thread/unsubscribe", unknown).await;
    assert_eq!(status["status"], "notLoaded");

    // A running turn closes the thread only once it ends.
    let thread = app
        .start_thread(&cwd, json!({"approvalPolicy":"untrusted"}))
        .await;
    let id = json!({"threadId":thread});
    app.start_turn(&thread, "run it").await;
    let approval = app.message().await;
    for status in ["unsubscribed", "notSubscribed"] {
        let reply = app.call("thread/unsubscribe", id.clone()).await;
        assert_eq!(reply["status"], status);
    }
    assert!(app
        .take_notes()
        .iter()
        .all(|n| n["method"] != "thread/closed"));
    app.send(json!({"id":approval["id"],"result":{"decision":"accept"}}))
        .await;
    let closed = app.until("thread/closed").await;
    assert_eq!(closed["params"], id);
    note(&app.take_notes(), "turn/completed");
    let read = app.call("thread/read", id.clone()).await;
    assert_eq!(read["thread"]["status"]["type"], "notLoaded");
    let again = app.call("thread/unsubscribe", id.clone()).await;
    assert_eq!(again["status"], "notLoaded");

    // Opening it again keeps what the client chose before; leaving an idle
    // thread closes it at once.
    let resumed = app.call("thread/resume", id.clone()).await;
    assert_eq!(resumed["approvalPolicy"], "untrusted", "{resumed}");
    assert_eq!(resumed["thread"]["status"]["type"], "idle");
    app.take_notes();
    let left = app.call("thread/unsubscribe", id.clone()).await;
    assert_eq!(left["status"], "unsubscribed");
    assert_eq!(app.until("thread/closed").await["params"], id);
    app.close().await;
}

#[tokio::test]
async fn app_server_declined_change_does_not_run_and_an_accepted_command_does() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Approval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());

    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app
        .start_thread(
            &cwd,
            json!({"approvalPolicy":"untrusted","sandbox":"workspace-write"}),
        )
        .await;
    let turn = app.start_turn(&thread, "write it").await;
    let request = app.message().await;
    assert_eq!(
        request["method"], "item/fileChange/requestApproval",
        "{request}"
    );
    assert_eq!(
        (
            request["params"]["threadId"].as_str(),
            request["params"]["turnId"].as_str()
        ),
        (Some(thread.as_str()), Some(turn.as_str()))
    );
    let waiting = app.until("thread/status/changed").await;
    assert_eq!(waiting["params"]["status"]["type"], "active");
    app.send(json!({"id":request["id"],"result":{"decision":"decline"}}))
        .await;
    app.until("turn/completed").await;
    let notes = app.take_notes();
    let change = completed(&notes, "fileChange");
    assert_eq!(change[0]["id"], request["params"]["itemId"]);
    assert_eq!(change[0]["status"], "declined", "{notes:?}");
    assert!(change[0]["changes"][0]["path"]
        .as_str()
        .unwrap()
        .ends_with("approval.txt"));
    assert!(
        notes.iter().any(|n| n["method"] == "thread/status/changed"
            && n["params"]["status"]["activeFlags"] == json!(["waitingOnApproval"])),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|n| n["method"] == "serverRequest/resolved"),
        "{notes:?}"
    );
    assert!(
        !Path::new(&cwd).join("approval.txt").exists(),
        "a declined Write ran"
    );
    app.close().await;

    // A shell command the client accepts runs.
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::ShellApproval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app
        .start_thread(&cwd, json!({"approvalPolicy":"untrusted"}))
        .await;
    app.start_turn(&thread, "run it").await;
    let request = app.message().await;
    assert_eq!(
        request["method"], "item/commandExecution/requestApproval",
        "{request}"
    );
    assert_eq!(
        request["params"]["command"],
        "printf should-not-run > approval-shell.txt"
    );
    app.send(json!({"id":request["id"],"result":{"decision":"accept"}}))
        .await;
    app.until("turn/completed").await;
    let notes = app.take_notes();
    let command = completed(&notes, "commandExecution");
    assert_eq!(command[0]["status"], "completed", "{notes:?}");
    assert_eq!(command[0]["exitCode"], 0);
    assert_eq!(
        std::fs::read_to_string(Path::new(&cwd).join("approval-shell.txt")).unwrap(),
        "should-not-run"
    );
    app.close().await;
}

#[tokio::test]
async fn app_server_session_approval_is_remembered_and_on_request_uses_auto_mode() {
    // `acceptForSession` on a command lets the next turn run the same
    // command without asking; `until` fails on any further approval request.
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::RepeatShellApproval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app
        .start_thread(&cwd, json!({"approvalPolicy":"untrusted"}))
        .await;
    app.start_turn(&thread, "run it").await;
    let request = app.message().await;
    assert_eq!(
        request["method"], "item/commandExecution/requestApproval",
        "{request}"
    );
    app.send(json!({"id":request["id"],"result":{"decision":"acceptForSession"}}))
        .await;
    app.until("turn/completed").await;
    app.take_notes();
    std::fs::remove_file(Path::new(&cwd).join("repeat-shell.txt")).unwrap();
    let notes = app.turn(&thread, "run it again").await;
    assert_eq!(
        completed(&notes, "commandExecution")[0]["status"],
        "completed",
        "{notes:?}"
    );
    assert!(Path::new(&cwd).join("repeat-shell.txt").exists());
    app.close().await;

    // A file edit allowed for the session is still asked about next time,
    // since a tool-wide rule would also cover protected paths.
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Approval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app
        .start_thread(&cwd, json!({"approvalPolicy":"untrusted"}))
        .await;
    for _ in 0..2 {
        app.start_turn(&thread, "write it").await;
        let request = app.message().await;
        assert_eq!(
            request["method"], "item/fileChange/requestApproval",
            "{request}"
        );
        app.send(json!({"id":request["id"],"result":{"decision":"acceptForSession"}}))
            .await;
        app.until("turn/completed").await;
        app.take_notes();
    }
    app.close().await;

    // Codex's default policy runs an ordinary Write without asking.
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Approval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app
        .start_thread(&cwd, json!({"approvalPolicy":"on-request"}))
        .await;
    let notes = app.turn(&thread, "write it").await;
    assert_eq!(
        completed(&notes, "fileChange")[0]["status"],
        "completed",
        "{notes:?}"
    );
    assert!(Path::new(&cwd).join("approval.txt").exists());
    app.close().await;
}

#[tokio::test]
async fn app_server_live_mode_change_withdraws_pending_approval() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::ShellApproval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app
        .start_thread(&cwd, json!({"permissionMode":"ask"}))
        .await;
    let turn = app.start_turn(&thread, "run it").await;
    let request = app.message().await;
    assert_eq!(request["method"], "item/commandExecution/requestApproval");
    let file = Path::new(&cwd).join("approval-shell.txt");
    assert!(!file.exists());
    #[cfg(target_os = "linux")]
    let worker = children(&app);
    app.error(
        "thread/settings/update",
        json!({"threadId":thread,"permissionMode":"unknown"}),
    )
    .await;
    assert!(!file.exists());
    app.take_notes();
    app.call(
        "thread/settings/update",
        json!({"threadId":thread,"permissionMode":"bypass"}),
    )
    .await;
    let settings = app.until("thread/settings/updated").await;
    assert_eq!(
        settings["params"]["threadSettings"]["permissionMode"],
        "bypass"
    );
    let resolved = app.until("serverRequest/resolved").await;
    assert_eq!(resolved["params"]["requestId"], request["id"]);
    app.send(json!({"id":request["id"],"result":{"decision":"decline"}}))
        .await;
    let done = app.until("turn/completed").await;
    assert_eq!(done["params"]["turn"]["id"], turn);
    assert_eq!(done["params"]["turn"]["status"], "completed");
    let notes = app.take_notes();
    assert_eq!(
        notes
            .iter()
            .filter(|n| n["method"] == "serverRequest/resolved")
            .count(),
        1
    );
    assert!(notes.iter().any(|n| n["method"] == "thread/status/changed"
        && n["params"]["status"]["activeFlags"] == json!([])));
    assert_eq!(
        completed(&notes, "commandExecution")[0]["status"],
        "completed"
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "should-not-run");
    #[cfg(target_os = "linux")]
    assert_eq!(children(&app), worker);
    app.close().await;
}

#[tokio::test]
async fn app_server_interrupt_during_approval_records_an_interrupted_turn() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Approval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());

    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app
        .start_thread(&cwd, json!({"approvalPolicy":"untrusted"}))
        .await;
    let turn = app.start_turn(&thread, "write it").await;
    let request = app.message().await;
    assert_eq!(
        request["method"], "item/fileChange/requestApproval",
        "{request}"
    );
    let occurrence = request["params"]["itemId"].as_str().unwrap().to_owned();
    app.take_notes();
    let asked = std::time::Instant::now();
    assert_eq!(
        app.call("turn/interrupt", json!({"threadId":thread,"turnId":turn}))
            .await,
        json!({})
    );
    let done = app.until("turn/completed").await;
    // The stopped turn exits by itself instead of waiting to be killed.
    assert!(
        asked.elapsed() < std::time::Duration::from_secs(5),
        "interrupt took {:?}",
        asked.elapsed()
    );
    assert_eq!(done["params"]["turn"]["id"], turn);
    assert_eq!(done["params"]["turn"]["status"], "interrupted");
    let statuses: Vec<_> = app
        .notes
        .iter()
        .filter(|n| n["method"] == "thread/status/changed")
        .map(|n| &n["params"]["status"]["type"])
        .collect();
    assert_eq!(statuses, ["idle"]);
    assert_eq!(
        note(&app.notes, "serverRequest/resolved")["params"]["requestId"],
        request["id"]
    );
    app.send(json!({"id":request["id"],"result":{"decision":"accept"}}))
        .await;
    assert!(
        !Path::new(&cwd).join("approval.txt").exists(),
        "an interrupted Write ran"
    );
    approval_cancellation::assert_cancelled_call(root.path(), &thread, &occurrence, "Write");
    let history = app
        .call(
            "thread/turns/list",
            json!({"threadId":thread,"sortDirection":"asc"}),
        )
        .await;
    assert_eq!(history["data"][0]["status"], "interrupted", "{history}");
    app.take_notes();

    // The thread keeps working after the interrupted turn.
    assert_eq!(agent_text(&app.turn(&thread, "continue").await), "reply-2");
    let idle = app
        .error("turn/interrupt", json!({"threadId":thread,"turnId":turn}))
        .await;
    assert!(
        idle["message"].as_str().unwrap().contains("no active turn"),
        "{idle}"
    );
    app.close().await;
}

/// The `dcl` children the server runs (Linux exposes them in `/proc`).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn app_server_read_only_sandbox_reaches_the_child_and_refuses_writes() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Approval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app
        .start_thread(
            &cwd,
            json!({"approvalPolicy":"on-request","sandbox":"read-only"}),
        )
        .await;
    let notes = app.turn(&thread, "write it").await;
    assert_ne!(
        completed(&notes, "fileChange")
            .first()
            .map(|item| item["status"].clone()),
        Some(json!("completed")),
        "{notes:?}"
    );
    assert!(!Path::new(&cwd).join("approval.txt").exists());
    #[cfg(target_os = "linux")]
    {
        let child = children(&app)[0];
        let argv = std::fs::read(format!("/proc/{child}/cmdline")).unwrap();
        let argv: Vec<_> = argv
            .split(|b| *b == 0)
            .map(String::from_utf8_lossy)
            .collect();
        let at = argv
            .iter()
            .position(|arg| arg == "--sandbox")
            .expect("--sandbox");
        assert_eq!(argv[at + 1], "read-only", "{argv:?}");
    }
    app.close().await;
}

fn children(app: &AppServer) -> Vec<u32> {
    let pid = app.child.id().unwrap();
    let mut found = Vec::new();
    for task in std::fs::read_dir(format!("/proc/{pid}/task")).unwrap() {
        let list =
            std::fs::read_to_string(task.unwrap().path().join("children")).unwrap_or_default();
        found.extend(list.split_whitespace().map(|p| p.parse::<u32>().unwrap()));
    }
    found.sort();
    found
}

#[tokio::test]
async fn app_server_keeps_one_dcl_per_thread_and_records_an_early_stop() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Text).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app
        .start_thread(
            &cwd,
            json!({"approvalPolicy":"never","sandbox":"workspace-write"}),
        )
        .await;
    app.take_notes();

    assert_eq!(agent_text(&app.turn(&thread, "first").await), "reply-1");
    #[cfg(target_os = "linux")]
    let first = children(&app);
    #[cfg(target_os = "linux")]
    assert_eq!(first.len(), 1, "one child serves the thread: {first:?}");
    assert_eq!(agent_text(&app.turn(&thread, "second").await), "reply-2");
    #[cfg(target_os = "linux")]
    assert_eq!(children(&app), first, "the second turn reused the child");

    // Other settings need a new child, which resumes the saved session.
    let id = app
        .request(
            "turn/start",
            json!({"threadId":thread,"effort":"high","input":[{"type":"text","text":"third"}]}),
        )
        .await;
    app.response(id).await;
    app.until("turn/completed").await;
    assert_eq!(agent_text(&app.take_notes()), "reply-3");
    #[cfg(target_os = "linux")]
    {
        let now = children(&app);
        assert_eq!(now.len(), 1, "{now:?}");
        assert_ne!(now, first, "a changed effort started a new child");
    }

    // A stop sent before the turn starts still records the message.
    let restarted = app
        .request(
            "turn/start",
            json!({"threadId":thread,"effort":"low","input":[{"type":"text","text":"stopped early"}]}),
        )
        .await;
    let turn = app.response(restarted).await["turn"]["id"].clone();
    assert_eq!(
        app.call("turn/interrupt", json!({"threadId":thread,"turnId":turn}))
            .await,
        json!({})
    );
    let done = app.until("turn/completed").await;
    assert_eq!(done["params"]["turn"]["status"], "interrupted", "{done}");
    app.take_notes();
    let history = app
        .call(
            "thread/turns/list",
            json!({"threadId":thread,"sortDirection":"asc"}),
        )
        .await;
    let turns = history["data"].as_array().unwrap();
    assert_eq!(turns.len(), 4, "{history}");
    assert_eq!(turns[3]["status"], "interrupted", "{history}");
    assert_eq!(
        turns[3]["items"][0]["content"][0]["text"], "stopped early",
        "{history}"
    );

    // The thread keeps working on the same child after the stop.
    #[cfg(target_os = "linux")]
    let before = children(&app);
    assert_eq!(agent_text(&app.turn(&thread, "after").await), "reply-4");
    #[cfg(target_os = "linux")]
    assert_eq!(children(&app), before);
    app.close().await;
}

impl AppServer {
    /// Collects notifications until the goal has this status.
    async fn until_goal(&mut self, status: &str) -> Value {
        loop {
            let goal = self.until("thread/goal/updated").await["params"]["goal"].clone();
            if goal["status"] == status {
                return goal;
            }
            let seen = |note: &Value| note["method"] == "thread/goal/updated";
            let at = self.notes.iter().position(seen).unwrap();
            self.notes.remove(at);
        }
    }
}

/// `/goal` on a phone: the goal starts the work in a new session, and goes on
/// in further turns until the check finds it met.
#[tokio::test]
async fn app_server_works_on_a_goal_until_it_is_met() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Goal(&["continue", "complete"])).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app.start_thread(&cwd, json!({})).await;
    let id = json!({"threadId":thread});
    assert_eq!(
        app.call("thread/goal/get", id.clone()).await,
        json!({"goal":null})
    );
    assert_eq!(
        app.call("thread/goal/clear", id.clone()).await,
        json!({"cleared":false})
    );
    for (params, why) in [
        (
            json!({"threadId":thread,"status":"paused"}),
            "no goal exists",
        ),
        (json!({"threadId":thread,"objective":"  "}), "objective"),
        (
            json!({"threadId":thread,"objective":"x","tokenBudget":5}),
            "budgets",
        ),
    ] {
        let error = app.error("thread/goal/set", params).await;
        assert!(error["message"].as_str().unwrap().contains(why), "{error}");
    }

    let set = app
        .call(
            "thread/goal/set",
            json!({"threadId":thread,"objective":" write both parts ","origin":"user"}),
        )
        .await;
    assert_eq!(set["goal"]["objective"], "write both parts", "{set}");
    assert_eq!(set["goal"]["status"], "active");
    assert_eq!(set["goal"]["threadId"], thread);
    let goal = app.until_goal("complete").await;
    assert!(goal["tokensUsed"].as_i64().unwrap() > 0, "{goal}");
    let notes = app.take_notes();
    let count = |method: &str| notes.iter().filter(|n| n["method"] == method).count();
    assert_eq!((count("turn/started"), count("turn/completed")), (2, 2));
    // Only the goal itself is the user's message.
    let said = completed(&notes, "userMessage");
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0]["content"][0]["text"], "write both parts");
    let got = app.call("thread/goal/get", id.clone()).await;
    assert_eq!(got["goal"]["status"], "complete");
    let error = app
        .error(
            "thread/goal/set",
            json!({"threadId":thread,"status":"active"}),
        )
        .await;
    assert!(
        error["message"].as_str().unwrap().contains("complete"),
        "{error}"
    );

    let read = app
        .call(
            "thread/read",
            json!({"threadId":thread,"includeTurns":true}),
        )
        .await;
    let turns = read["thread"]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2, "{read}");
    let kinds = |turn: &Value| -> Vec<String> {
        let items = turn["items"].as_array().unwrap();
        items
            .iter()
            .map(|item| item["type"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(kinds(&turns[0]), ["userMessage", "agentMessage"]);
    assert_eq!(kinds(&turns[1]), ["agentMessage"]);
    let requests = server.fixture.requests.lock().unwrap().clone();
    let step = requests
        .iter()
        .filter(|body| !is_goal_check(body) && body["tools"].is_array())
        .nth(1);
    assert!(step.unwrap().to_string().contains("write the second part"));

    assert_eq!(
        app.call("thread/goal/clear", id.clone()).await,
        json!({"cleared":true})
    );
    app.until("thread/goal/cleared").await;
    assert_eq!(app.call("thread/goal/get", id).await, json!({"goal":null}));
    app.close().await;
}

/// The phone's stop button pauses the goal, then interrupts the turn.
#[tokio::test]
async fn app_server_pauses_resumes_and_replaces_a_goal() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Goal(&["continue", "continue", "blocked"])).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app.start_thread(&cwd, json!({})).await;
    let pause = json!({"threadId":thread,"status":"paused","origin":"user"});
    // Right after the start, before the new session has stored its goal.
    app.call(
        "thread/goal/set",
        json!({"threadId":thread,"objective":"first"}),
    )
    .await;
    let paused = app.call("thread/goal/set", pause.clone()).await;
    assert_eq!(paused["goal"]["status"], "paused", "{paused}");
    app.until("turn/completed").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let got = app
        .call("thread/goal/get", json!({"threadId":thread}))
        .await;
    assert_eq!(got["goal"]["status"], "paused", "{got}");
    let checks = || {
        server
            .fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|b| is_goal_check(b))
            .count()
    };
    assert_eq!(checks(), 0);

    // A pause right after taking it up again holds too.
    let resume = json!({"threadId":thread,"status":"active","origin":"user"});
    app.take_notes();
    app.call("thread/goal/set", resume).await;
    app.call("thread/goal/set", pause.clone()).await;
    app.until("turn/completed").await;
    let got = app
        .call("thread/goal/get", json!({"threadId":thread}))
        .await;
    assert_eq!(got["goal"]["status"], "paused", "{got}");
    assert_eq!(checks(), 0);

    // Resumed, it goes on until the check reports that it is blocked.
    app.take_notes();
    let resumed = app
        .call(
            "thread/goal/set",
            json!({"threadId":thread,"status":"active","origin":"user"}),
        )
        .await;
    assert_eq!(resumed["goal"]["objective"], "first");
    assert_eq!(resumed["goal"]["status"], "active");
    app.until_goal("blocked").await;
    assert_eq!(checks(), 3);
    app.take_notes();

    // A goal can be replaced, and a message still works without one.
    app.call(
        "thread/goal/set",
        json!({"threadId":thread,"objective":"second"}),
    )
    .await;
    let goal = app.until_goal("blocked").await;
    assert_eq!(goal["objective"], "second");
    app.call("thread/goal/clear", json!({"threadId":thread}))
        .await;
    app.take_notes();
    let notes = app.turn(&thread, "hello").await;
    assert!(notes.iter().all(|n| n["method"] != "thread/goal/updated"));
    assert_eq!(checks(), 4);
    app.close().await;
}

#[tokio::test]
async fn app_server_interrupt_pauses_the_goal() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::ShellApproval).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app
        .start_thread(&cwd, json!({"approvalPolicy":"untrusted"}))
        .await;
    app.call(
        "thread/goal/set",
        json!({"threadId":thread,"objective":"run it"}),
    )
    .await;
    let approval = app.message().await;
    assert_eq!(approval["method"], "item/commandExecution/requestApproval");
    app.call("turn/interrupt", json!({"threadId":thread,"turnId":"live"}))
        .await;
    let done = app.until("turn/completed").await;
    assert_eq!(done["params"]["turn"]["status"], "interrupted", "{done}");
    let got = app
        .call("thread/goal/get", json!({"threadId":thread}))
        .await;
    assert_eq!(got["goal"]["status"], "paused", "{got}");
    app.close().await;
}

/// A message sent while the goal is being checked does not wait for the check.
#[tokio::test]
async fn app_server_message_goes_before_a_running_goal_check() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Goal(&["continue", "slow"])).await;
    let _release = ReleaseHeld(server.fixture.release.clone());
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app.start_thread(&cwd, json!({})).await;
    app.call(
        "thread/goal/set",
        json!({"threadId":thread,"objective":"first"}),
    )
    .await;
    app.until("turn/completed").await;
    let checks = || {
        server
            .fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|b| is_goal_check(b))
            .count()
    };
    while checks() == 0 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    app.take_notes();
    let sent = std::time::Instant::now();
    let notes = app.turn(&thread, "one more thing").await;
    assert!(sent.elapsed() < Duration::from_secs(20));
    assert!(agent_text(&notes).starts_with("reply-"), "{notes:?}");
    app.call("thread/goal/clear", json!({"threadId":thread}))
        .await;
    app.close().await;
}

#[tokio::test]
async fn app_server_goal_without_progress_ends_paused() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Goal(&["continue"])).await;
    write_provider(root.path(), &server.url);
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let thread = app.start_thread(&cwd, json!({})).await;
    app.call(
        "thread/goal/set",
        json!({"threadId":thread,"objective":"never met"}),
    )
    .await;
    app.until_goal("paused").await;
    let turns = app
        .take_notes()
        .iter()
        .filter(|n| n["method"] == "turn/completed")
        .count();
    // The first turn and the 50 automatic ones a goal gets by default.
    assert_eq!(turns, 51);
    app.close().await;
}

/// The effort of the latest model request, as sent to the provider.
fn sent_effort(server: &Server) -> Value {
    let requests = server.fixture.requests.lock().unwrap();
    let body = requests.last().unwrap();
    match &body["reasoning_effort"] {
        Value::Null => body["reasoning"]["effort"].clone(),
        effort => effort.clone(),
    }
}

#[tokio::test]
async fn app_server_offers_efforts_and_modes_and_applies_the_chosen_ones() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::Text).await;
    write_provider(root.path(), &server.url);
    let file = root.path().join("data/config/config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    config["effort"] = json!("medium");
    config["providers"][0]["models"][0]["thinking_level_map"] =
        json!({"low":"low","medium":"medium","high":"high"});
    std::fs::write(&file, config.to_string()).unwrap();
    let cwd = project(root.path());
    let mut app = AppServer::start(root.path());
    app.initialize().await;

    let models = app.call("model/list", json!({})).await;
    let model = &models["data"][0];
    let efforts: Vec<_> = model["supportedReasoningEfforts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|effort| effort["reasoningEffort"].as_str().unwrap())
        .collect();
    assert_eq!(efforts, ["low", "medium", "high"]);
    assert_eq!(model["defaultReasoningEffort"], "medium");
    let modes = app.call("permissionMode/list", json!({})).await;
    let modes: Vec<_> = modes["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|mode| (mode["id"].as_str().unwrap(), mode["isDefault"] == true))
        .collect();
    assert_eq!(modes.len(), 6, "{modes:?}");
    assert!(modes.contains(&("auto", true)) && modes.contains(&("plan", false)));

    // Without a choice a new thread gets the saved default.
    let started = app.call("thread/start", json!({"cwd":cwd})).await;
    let thread = started["thread"]["id"].as_str().unwrap().to_owned();
    assert_eq!(started["reasoningEffort"], "medium");
    assert_eq!(started["permissionMode"], "auto");
    assert_eq!(started["autoClassifierConfigured"], false);
    app.turn(&thread, "one").await;
    assert_eq!(sent_effort(&server), "medium");

    // The client's choice wins and is confirmed.
    app.take_notes();
    app.call(
        "thread/settings/update",
        json!({"threadId":thread,"effort":"high","permissionMode":"plan"}),
    )
    .await;
    let settings = note(&app.take_notes(), "thread/settings/updated").clone();
    let settings = &settings["params"]["threadSettings"];
    assert_eq!(settings["permissionMode"], "plan", "{settings}");
    assert!(settings.get("autoClassifierConfigured").is_none());
    assert_eq!(settings["effort"], "high");
    app.turn(&thread, "two").await;
    assert_eq!(sent_effort(&server), "high");
    #[cfg(target_os = "linux")]
    {
        let argv = std::fs::read(format!("/proc/{}/cmdline", children(&app)[0])).unwrap();
        let argv = String::from_utf8_lossy(&argv).replace('\0', " ");
        assert!(argv.contains("--permission-mode plan"), "{argv}");
    }

    let back = json!({"threadId":thread,"effort":"default"});
    let back = app.call("thread/resume", back).await;
    assert_eq!(back["reasoningEffort"], "medium");
    app.turn(&thread, "back").await;
    assert_eq!(sent_effort(&server), "medium");
    app.call("thread/resume", json!({"threadId":thread,"effort":"high"}))
        .await;
    app.turn(&thread, "high again").await;

    // An unknown mode is refused and changes nothing.
    let wrong = json!({"threadId":thread,"effort":"low","permissionMode":"example"});
    let error = app.error("thread/resume", wrong).await;
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("permissionMode"));
    app.error(
        "thread/start",
        json!({"cwd":cwd,"permissionMode":"example"}),
    )
    .await;
    let kept = app.call("thread/resume", json!({"threadId":thread})).await;
    assert_eq!(kept["permissionMode"], "plan");
    assert_eq!(kept["reasoningEffort"], "high");
    // The latest choice counts, also when a client only knows policies.
    let policy = json!({"threadId":thread,"approvalPolicy":"untrusted"});
    let policy = app.call("thread/resume", policy).await;
    assert_eq!(policy["permissionMode"], "ask");
    app.close().await;

    // A thread keeps its effort after a restart and when the default changes.
    config["effort"] = json!("low");
    std::fs::write(&file, config.to_string()).unwrap();
    let mut app = AppServer::start(root.path());
    app.initialize().await;
    let resume = json!({"threadId":thread,"permissionMode":"accept-edits"});
    let resumed = app.call("thread/resume", resume).await;
    assert_eq!(resumed["permissionMode"], "accept-edits");
    assert_eq!(resumed["reasoningEffort"], "high");
    app.turn(&thread, "three").await;
    assert_eq!(sent_effort(&server), "high");
    app.close().await;
}
