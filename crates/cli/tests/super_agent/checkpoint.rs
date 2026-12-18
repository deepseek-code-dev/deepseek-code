//! A real `dcl` process runs a Checkpoint session: a Supervisor model drives an
//! Operator model through checks. The fixture serves both and records requests.
use axum::{extract::State, response::IntoResponse, routing::post, Json, Router};
use deepseek_code_core::{
    db::session_store::{settings, Stores},
    orchestration::checkpoint::{CheckpointConfig, RoleModel, Task, TaskStatus},
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

enum Reply {
    Call(&'static str, Value),
    Text(&'static str),
}

#[derive(Clone, Default)]
struct Fixture {
    supervisor: Arc<Mutex<VecDeque<Reply>>>,
    operator: Arc<Mutex<VecDeque<Reply>>>,
    requests: Arc<Mutex<Vec<Value>>>,
    /// The model and its session, parent and role headers.
    sent: Arc<Mutex<Vec<(String, [Option<String>; 3])>>>,
}

impl Fixture {
    fn of(&self, model: &str) -> Vec<Value> {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|body| body["model"] == model && body["tools"].is_array())
            .cloned()
            .collect()
    }
}

async fn respond(
    State(fixture): State<Fixture>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    fixture.requests.lock().unwrap().push(body.clone());
    let header = |name: &str| headers.get(name).map(|value| value.to_str().unwrap().to_owned());
    fixture.sent.lock().unwrap().push((
        body["model"].as_str().unwrap().to_owned(),
        [header("x-dcl-session-id"), header("x-parent-session-id"), header("x-dcl-role")],
    ));
    let operator = body["model"] == "worker-model";
    let script = if operator { &fixture.operator } else { &fixture.supervisor };
    // A request without tools is a title or another side request.
    let reply = if body["tools"].is_array() { script.lock().unwrap().pop_front() } else { None };
    let (mut delta, reason) = match reply.unwrap_or(Reply::Text("end of script")) {
        Reply::Text(text) => (json!({"content":text}), "stop"),
        Reply::Call(name, input) => (
            json!({"tool_calls":[{"index":0,"id":uuid::Uuid::new_v4(),"type":"function",
                "function":{"name":name,"arguments":input.to_string()}}]}),
            "tool_calls",
        ),
    };
    if operator {
        delta["reasoning_content"] = json!("worker thought");
    }
    let used = if operator { 210_000 } else { 1_000 };
    let frames = [
        json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]}),
        json!({"choices":[],"usage":{"prompt_tokens":used,"completion_tokens":10,"total_tokens":used + 10}}),
    ];
    let mut stream: String = frames.iter().map(|frame| format!("data: {frame}\n\n")).collect();
    stream.push_str("data: [DONE]\n\n");
    ([("content-type", "text/event-stream")], stream).into_response()
}

struct Bench {
    root: tempfile::TempDir,
    fixture: Fixture,
    session: String,
    server: tokio::task::JoinHandle<()>,
}

impl Bench {
    async fn new(calls_per_check: u32) -> Self {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v1/chat/completions", post(respond))
            .with_state(fixture.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let bench = Self {
            root,
            fixture,
            session: uuid::Uuid::new_v4().to_string(),
            server,
        };
        std::fs::create_dir_all(bench.workspace()).unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "base"],
        ] {
            let done = std::process::Command::new("git").args(args).current_dir(bench.workspace()).status();
            assert!(done.unwrap().success());
        }
        let model = |id: &str| json!({"id":id,"name":id,"enabled":true,"context_window":400_000,
            "max_tokens":4096,"supports_web_search":false,"supports_vision":false});
        deepseek_code_core::data_layout::write_config_file(
            bench.data().join("config/providers.json"),
            json!([{"id":"fixture","name":"Fixture","base_url":base,"api_key":"fixture-only",
                "api_format":"openai","enabled":true,
                "models":[model("gpt-supervisor"),model("worker-model")]}])
            .to_string(),
        )
        .unwrap();
        CheckpointConfig {
            operator: RoleModel {
                model: Some("fixture::worker-model".into()),
                effort: Some("high".into()),
            },
            calls_per_check,
            ..Default::default()
        }
        .save(&bench.data())
        .unwrap();
        bench
    }

    fn data(&self) -> PathBuf {
        self.root.path().join("data")
    }

    fn workspace(&self) -> PathBuf {
        self.root.path().join("workspace")
    }

    fn script(&self, supervisor: Vec<Reply>, operator: Vec<Reply>) {
        self.fixture.supervisor.lock().unwrap().extend(supervisor);
        self.fixture.operator.lock().unwrap().extend(operator);
    }

    async fn turn(&self, resume: bool, prompt: &str) -> Vec<Value> {
        let exe: &Path = env!("CARGO_BIN_EXE_dcl").as_ref();
        let mut cmd = tokio::process::Command::new(exe);
        cmd.args(["--print", "--output-format", "stream-json", "--verbose", "--record-requests", "--data-dir"])
            .arg(self.data())
            .arg("--path")
            .arg(self.workspace())
            .args(["--provider", "fixture", "--model", "gpt-supervisor"])
            .args(["--permission-mode", "bypassPermissions"]);
        if resume {
            cmd.arg("--resume").arg(&self.session);
        } else {
            cmd.args(["--role", "supervisor", "--session-id"]).arg(&self.session);
        }
        for (key, _) in std::env::vars() {
            if key.starts_with("DEEPSEEK_CODE") {
                cmd.env_remove(key);
            }
        }
        cmd.arg(prompt).stdin(Stdio::null()).kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(90), cmd.output())
            .await
            .expect("dcl turn timed out")
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(self.fixture.supervisor.lock().unwrap().is_empty(), "unused Supervisor replies");
        assert!(self.fixture.operator.lock().unwrap().is_empty(), "unused Operator replies");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn task(&self) -> Task {
        Stores::open(&self.data())
            .unwrap()
            .open_session(&self.session)
            .unwrap()
            .read(|r| r.setting(settings::CHECKPOINT_TASK))
            .unwrap()
            .expect("a saved task")
    }

    /// The tool results the Supervisor had seen by its last request.
    fn supervisor_results(&self) -> Vec<String> {
        let last = self.fixture.of("gpt-supervisor").pop().unwrap();
        let messages = last["messages"].as_array().unwrap();
        messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .map(|message| message["content"].as_str().unwrap_or_default().to_owned())
            .collect()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn names(request: &Value) -> Vec<&str> {
    let tools = request["tools"].as_array().unwrap();
    tools.iter().filter_map(|tool| tool["function"]["name"].as_str()).collect()
}

fn start(goal: &str) -> Reply {
    Reply::Call("OperatorStart", json!({"goal":goal,"criteria":["a.txt exists"],"instructions":"create a.txt"}))
}

#[tokio::test]
async fn the_supervisor_corrects_and_accepts_one_operator_session() {
    let bench = Bench::new(2).await;
    let pass = |checks: Value, criteria: Value| {
        Reply::Call("OperatorCheck", json!({"verdict":"pass","progress":true,"reason":"seen","criteria":criteria,"checks":checks}))
    };
    let shown = json!([{"id":"C1","met":true,"evidence":"git lists a.txt"}]);
    bench.script(
        vec![
            Reply::Call("Write", json!({"file_path":"sup.txt","content":"x"})),
            Reply::Call("Bash", json!({"command":"touch ../sup-shell.txt && echo ran"})),
            start("make a file"),
            Reply::Call("OperatorCheck", json!({"verdict":"correct","progress":true,"reason":"drifted","stop":"more files","next":"stop here","verify":"ls"})),
            pass(json!([]), json!([])),
            pass(json!(["false"]), shown.clone()),
            pass(json!(["test -f a.txt"]), shown),
            Reply::Text("all done"),
        ],
        vec![
            Reply::Call("Write", json!({"file_path":"a.txt","content":"hello"})),
            Reply::Call("Bash", json!({"command":"echo checked; exit 3"})),
            Reply::Text("STATUS: done\nCreated a.txt"),
        ],
    );
    let events = bench.turn(false, "make a file").await;

    // Each step is announced under the Supervisor's call and can be read back.
    let shown: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "operator_call")
        .map(|event| (event["sequence"].as_u64().unwrap(), event["name"].as_str().unwrap(), event["output"].is_string()))
        .collect();
    assert_eq!(shown, [(1, "Write", false), (1, "Write", true), (2, "Bash", false), (2, "Bash", true)]);
    let call = events.iter().find(|event| event["type"] == "operator_call").unwrap()["parent_id"].as_str().unwrap();
    let stores = Stores::open(&bench.data()).unwrap();
    let saved = stores
        .open_session(&bench.session)
        .unwrap()
        .operator_calls(call)
        .unwrap()
        .0;
    let counts = stores
        .open_session(&bench.session)
        .unwrap()
        .operator_call_counts()
        .unwrap();
    assert_eq!(counts.get(call), Some(&2));
    // Its reasoning is shown too, and read back before the call it led to.
    let thoughts = events
        .iter()
        .filter(|event| event["type"] == "operator_thinking")
        .count();
    assert_eq!(thoughts, 3);
    assert!(
        saved.iter().all(|step| step.thinking == ["worker thought"]),
        "{saved:?}"
    );
    let saved: Vec<_> = saved
        .iter()
        .map(|step| (step.sequence, step.tool.name.as_str()))
        .collect();
    assert_eq!(saved, [(1, "Write"), (2, "Bash")]);

    // One request log holds both roles.
    let sent = bench.fixture.sent.lock().unwrap().clone();
    let role = |model: &str| sent.iter().filter(|(id, ..)| id == model).cloned().collect::<Vec<_>>();
    let session = Some(bench.session.clone());
    for (_, headers) in role("worker-model") {
        assert_eq!(headers, [session.clone(), None, Some("operator".into())]);
    }
    for (_, headers) in role("gpt-supervisor") {
        assert_eq!(headers, [session.clone(), None, None]);
    }
    let records = bench.data().join("diagnostics/request-records");
    let sessions: Vec<_> = std::fs::read_dir(&records).unwrap().flatten()
        .filter(|entry| entry.path().is_dir()).map(|entry| entry.file_name().into_string().unwrap()).collect();
    assert_eq!(sessions, [bench.session.clone()]);
    let listed = deepseek_code_core::native_engine::request_recording::list(&bench.data(), &bench.session).unwrap();
    assert_eq!(listed.matches("purpose=\"operator\" model=\"worker-model\"").count(), 3, "{listed}");

    let supervisor = bench.fixture.of("gpt-supervisor");
    let offered = names(&supervisor[0]);
    assert!(offered.contains(&"OperatorStart") && offered.contains(&"Read"), "{offered:?}");
    for tool in ["Bash", "TaskGet", "TaskStop"] {
        assert!(offered.contains(&tool), "{tool} not in {offered:?}");
    }
    for tool in ["Write", "Edit", "ApplyPatch", "Agent", "ToolLoad"] {
        assert!(!offered.contains(&tool), "{tool} in {offered:?}");
    }
    let system = supervisor[0]["messages"][0]["content"].to_string();
    assert!(system.contains("# Supervisor") && !system.contains("# Behavior"), "{system}");

    let operator = bench.fixture.of("worker-model");
    assert_eq!(operator.len(), 3);
    let offered = names(&operator[0]);
    assert!(!offered.contains(&"OperatorStart") && !offered.contains(&"Restart"), "{offered:?}");
    assert!(offered.contains(&"Bash"), "{offered:?}");
    let first = operator[0].to_string();
    assert!(first.contains("You are the Operator") && !first.contains("# Supervisor"), "{first}");
    assert_eq!(operator[0]["reasoning_effort"], "high", "{first}");
    // The gpt-* Supervisor lowers the Operator's reminder to 200k tokens.
    assert!(!first.contains("200000-token"));
    assert!(operator[1].to_string().contains("200000-token"), "{}", operator[1]);
    // The same session goes on with the earlier calls in its history.
    let last = operator[2].to_string();
    assert!(last.contains("echo checked") && last.contains("Stop: more files"), "{last}");

    let results = bench.supervisor_results();
    assert_eq!(results.len(), 7, "{results:#?}");
    assert!(results[1].contains("ran"), "{}", results[1]);
    assert!(bench.workspace().join("../sup-shell.txt").exists());
    assert!(!bench.workspace().join("sup.txt").exists());
    for part in ["2 model calls since the last check", "a.txt", "$ echo checked; exit 3", "[exit 3]"] {
        assert!(results[2].contains(part), "{part}: {}", results[2]);
    }
    assert!(results[3].contains("says it is done; not accepted yet"), "{}", results[3]);
    assert!(results[3].contains("nothing changed since the previous check"), "{}", results[3]);
    assert!(results[4].contains("C1 not shown to be met"), "{}", results[4]);
    assert!(results[5].contains("Not accepted") && results[5].contains("$ false"), "{}", results[5]);
    assert!(results[6].starts_with("Accepted."), "{}", results[6]);

    let task = bench.task();
    assert_eq!((task.status, task.calls_used), (TaskStatus::Passed, 3));
    assert_eq!(task.checks.len(), 2);
}

#[tokio::test]
async fn a_stalled_task_pauses_and_goes_on_in_a_new_process() {
    let bench = Bench::new(1).await;
    let go = |progress: bool| {
        Reply::Call("OperatorCheck", json!({"verdict":"continue","progress":progress,"reason":"looked"}))
    };
    let look = || Reply::Call("Bash", json!({"command":"ls"}));
    bench.script(
        vec![start("make a file"), go(false), go(false), go(true), start("again"), Reply::Text("stuck")],
        vec![look(), look()],
    );
    bench.turn(false, "make a file").await;
    let results = bench.supervisor_results();
    assert!(results[2].contains("Paused: 2 checks in a row"), "{}", results[2]);
    assert!(results[3].contains("paused until the user replies"), "{}", results[3]);
    assert!(results[4].contains("already open in this turn"), "{}", results[4]);
    let paused = bench.task();
    assert_eq!(paused.status, TaskStatus::Paused);

    bench.script(vec![go(true), Reply::Text("went on")], vec![look()]);
    bench.turn(true, "go on").await;
    let request = bench.fixture.of("gpt-supervisor").pop().unwrap().to_string();
    assert!(request.contains("The task is paused until the user decides"), "{request}");
    let resumed = bench.task();
    assert_eq!(resumed.status, TaskStatus::AwaitingCheck);
    assert_eq!(resumed.operator_session, paused.operator_session);
    assert_eq!(resumed.calls_used, 3);
    let operator = bench.fixture.of("worker-model").pop().unwrap();
    let calls = operator["messages"].as_array().unwrap().iter();
    assert_eq!(calls.filter(|message| message["role"] == "tool").count(), 2, "{operator}");
}

/// The model in the footer is also the one that does the work.
#[tokio::test]
async fn an_operator_on_the_session_model_does_not_use_the_supervisors() {
    let bench = Bench::new(2).await;
    CheckpointConfig::default().save(&bench.data()).unwrap();
    bench.script(vec![Reply::Text("hello")], vec![]);
    bench.turn(false, "hi").await;
    Stores::open(&bench.data())
        .unwrap()
        .open_session(&bench.session)
        .unwrap()
        .write(|w| {
            w.set_setting(
                settings::CHECKPOINT_SESSION_MODEL,
                &RoleModel {
                    model: Some("fixture::worker-model".into()),
                    effort: Some("low".into()),
                },
            )
        })
        .unwrap();
    bench.script(
        vec![start("make a file"), Reply::Text("stopped")],
        vec![Reply::Text("STATUS: blocked\nNothing to do")],
    );
    bench.turn(true, "make a file").await;
    let operator = bench.fixture.of("worker-model");
    assert_eq!(operator.len(), 1);
    assert_eq!(operator[0]["reasoning_effort"], "low");
}
