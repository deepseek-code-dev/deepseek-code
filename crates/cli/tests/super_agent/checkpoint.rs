//! A real `dcl` process runs a Checkpoint session: a Supervisor and an Operator
//! model take turns in it. The fixture serves both and records requests.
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
    /// A call whose usage report fills the context window.
    Full(&'static str, Value),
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
    let reply = reply.unwrap_or(Reply::Text("end of script"));
    let used = if matches!(reply, Reply::Full(..)) { 395_000 } else { 1_000 };
    let (mut delta, reason) = match reply {
        Reply::Text(text) => (json!({"content":text}), "stop"),
        Reply::Call(name, input) | Reply::Full(name, input) => (
            json!({"tool_calls":[{"index":0,"id":uuid::Uuid::new_v4(),"type":"function",
                "function":{"name":name,"arguments":input.to_string()}}]}),
            "tool_calls",
        ),
    };
    if operator {
        delta["reasoning_content"] = json!("worker thought");
    }
    let frames = [
        json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]}),
        json!({"choices":[],"usage":{"prompt_tokens":used,"completion_tokens":10,"total_tokens":used + 10}}),
    ];
    let mut stream: String = frames.iter().map(|frame| format!("data: {frame}\n\n")).collect();
    stream.push_str("data: [DONE]\n\n");
    ([("content-type", "text/event-stream")], stream).into_response()
}

/// The Operator over the Anthropic protocol.
async fn respond_anthropic(
    State(fixture): State<Fixture>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    fixture.requests.lock().unwrap().push(body.clone());
    assert!(body["tools"].is_array());
    assert_eq!(headers.get("x-dcl-role").unwrap(), "operator");
    let reply = fixture.operator.lock().unwrap().pop_front();
    let (block, delta, reason) = match reply.unwrap_or(Reply::Text("end of script")) {
        Reply::Text(text) => (json!({"type":"text","text":""}), json!({"type":"text_delta","text":text}), "end_turn"),
        Reply::Call(name, input) | Reply::Full(name, input) => (
            json!({"type":"tool_use","id":uuid::Uuid::new_v4(),"name":name,"input":{}}),
            json!({"type":"input_json_delta","partial_json":input.to_string()}),
            "tool_use",
        ),
    };
    let stream: String = [
        json!({"type":"message_start","message":{"id":"m","type":"message","role":"assistant","model":"claude-worker","content":[],"usage":{"input_tokens":10,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":block}),
        json!({"type":"content_block_delta","index":0,"delta":delta}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":{"output_tokens":5}}),
        json!({"type":"message_stop"}),
    ]
    .iter()
    .map(|frame| format!("event: {}\ndata: {frame}\n\n", frame["type"].as_str().unwrap()))
    .collect();
    ([("content-type", "text/event-stream")], stream).into_response()
}

struct Bench {
    root: tempfile::TempDir,
    fixture: Fixture,
    session: String,
    server: tokio::task::JoinHandle<()>,
}

impl Bench {
    async fn new(calls_per_check: impl Into<Option<u32>>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v1/chat/completions", post(respond))
            .route("/v1/messages", post(respond_anthropic))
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
                "models":[model("gpt-supervisor"),model("worker-model")]},
                {"id":"other","name":"Other","base_url":base,"api_key":"fixture-only",
                "api_format":"anthropic","enabled":true,"models":[model("claude-worker")]}])
            .to_string(),
        )
        .unwrap();
        CheckpointConfig {
            operator: RoleModel {
                model: Some("fixture::worker-model".into()),
                effort: Some("high".into()),
            },
            calls_per_check: calls_per_check.into(),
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

    /// The tool results in the last request, whoever made the calls.
    fn results(&self) -> Vec<String> {
        let requests = self.fixture.requests.lock().unwrap();
        let last = requests.iter().rfind(|body| body["tools"].is_array()).unwrap();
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
async fn two_models_take_turns_in_one_conversation() {
    let bench = Bench::new(2).await;
    let pass = |checks: Value, criteria: Value| {
        Reply::Call("OperatorCheck", json!({"verdict":"pass","progress":true,"reason":"seen","criteria":criteria,"checks":checks}))
    };
    let shown = json!([{"id":"C1","met":true,"evidence":"git lists a.txt"}]);
    bench.script(
        vec![
            Reply::Call("Bash", json!({"command":"echo supervisor looked"})),
            start("make a file"),
            Reply::Call("OperatorCheck", json!({"verdict":"correct","progress":true,"reason":"drifted","stop":"more files","next":"stop here","verify":"ls"})),
            pass(json!([]), json!([])),
            pass(json!(["false"]), shown.clone()),
            pass(json!(["test -f a.txt"]), shown),
            Reply::Text("all done"),
        ],
        vec![
            Reply::Call("Write", json!({"file_path":"a.txt","content":"hello"})),
            Reply::Call("OperatorCheck", json!({"verdict":"pass","progress":true,"reason":"mine"})),
            Reply::Text("STATUS: done\nCreated a.txt"),
        ],
    );
    let events = bench.turn(false, "make a file").await;
    let roles: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "checkpoint_role")
        .map(|event| event["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["supervisor", "operator", "supervisor", "operator", "supervisor"]);
    let result = events.iter().find(|event| event["type"] == "result").unwrap();
    assert_eq!(result["result"], "all done");

    // Both models get the same prompt and tools, and every request continues
    // the one before it.
    let requests: Vec<Value> = {
        let all = bench.fixture.requests.lock().unwrap();
        all.iter().filter(|body| body["tools"].is_array()).cloned().collect()
    };
    let order: Vec<_> = requests.iter().map(|body| body["model"].as_str().unwrap()).collect();
    let (s, o) = ("gpt-supervisor", "worker-model");
    assert_eq!(order, [s, s, o, o, s, o, s, s, s, s]);
    let offered = names(&requests[0]);
    for tool in ["OperatorStart", "OperatorCheck", "Bash", "Write", "Edit"] {
        assert!(offered.contains(&tool), "{tool} not in {offered:?}");
    }
    let plain = |message: &Value| (message["role"].clone(), message["content"].clone());
    for pair in requests.windows(2) {
        assert_eq!(pair[0]["tools"], pair[1]["tools"]);
        let (before, after) = (
            pair[0]["messages"].as_array().unwrap(),
            pair[1]["messages"].as_array().unwrap(),
        );
        assert!(after.len() > before.len());
        for (old, new) in before.iter().zip(after) {
            assert_eq!(plain(old), plain(new));
        }
    }
    let system = requests[0]["messages"][0]["content"].to_string();
    assert!(system.contains("## As the Supervisor") && system.contains("# Behavior"), "{system}");
    assert_eq!(requests[2]["reasoning_effort"], "high");
    assert!(requests[2].to_string().contains("supervisor looked"), "the Operator sees it");

    // One session and one request log hold both roles.
    let sent = bench.fixture.sent.lock().unwrap().clone();
    let session = Some(bench.session.clone());
    for (model, headers) in sent {
        let role = (model == o).then(|| "operator".to_owned());
        assert_eq!(headers, [session.clone(), None, role]);
    }
    let records = bench.data().join("diagnostics/request-records");
    let sessions = std::fs::read_dir(&records).unwrap().flatten().filter(|entry| entry.path().is_dir()).count();
    assert_eq!(sessions, 1);
    let listed = deepseek_code_core::native_engine::request_recording::list(&bench.data(), &bench.session).unwrap();
    assert_eq!(listed.matches("purpose=\"operator\" model=\"worker-model\"").count(), 3, "{listed}");
    let marked: Vec<String> = Stores::open(&bench.data())
        .unwrap()
        .open_session(&bench.session)
        .unwrap()
        .read(|r| r.setting(settings::OPERATOR_REQUESTS))
        .unwrap()
        .unwrap();
    assert_eq!(marked.len(), 3);

    let results = bench.results();
    assert_eq!(results.len(), 8, "{results:#?}");
    assert!(results[1].starts_with("You are the Operator now") && results[1].contains("C1: a.txt exists"), "{}", results[1]);
    assert!(results[3].contains("Only the Supervisor can use this tool"), "{}", results[3]);
    assert!(results[4].contains("Stop: more files"), "{}", results[4]);
    assert!(results[5].contains("C1 not shown to be met"), "{}", results[5]);
    assert!(results[6].contains("Not accepted") && results[6].contains("$ false"), "{}", results[6]);
    assert!(results[7].starts_with("Accepted."), "{}", results[7]);
    let last = |index: usize| requests[index]["messages"].as_array().unwrap().last().unwrap()["content"].to_string();
    for part in ["You are the Supervisor again", "2 model calls since the last check", "a.txt"] {
        assert!(last(4).contains(part), "{part}: {}", last(4));
    }
    for part in ["says it is done; not accepted yet", "nothing changed since the previous check"] {
        assert!(last(6).contains(part), "{part}: {}", last(6));
    }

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
    let results = bench.results();
    assert!(results[4].contains("Paused: 2 checks in a row"), "{}", results[4]);
    assert!(results[5].contains("paused until the user replies"), "{}", results[5]);
    assert!(results[6].contains("already open in this turn"), "{}", results[6]);
    assert_eq!(bench.task().status, TaskStatus::Paused);

    bench.script(vec![go(true), Reply::Text("went on")], vec![look()]);
    bench.turn(true, "go on").await;
    let request = bench.fixture.of("gpt-supervisor").pop().unwrap().to_string();
    assert!(request.contains("The task is paused until the user decides"), "{request}");
    // The hand-overs of the earlier turn are still in the history.
    assert_eq!(request.matches("You are the Supervisor again").count(), 3, "{request}");
    let resumed = bench.task();
    assert_eq!((resumed.status, resumed.calls_used), (TaskStatus::AwaitingCheck, 3));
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

#[tokio::test]
async fn the_models_may_speak_different_protocols() {
    let bench = Bench::new(2).await;
    CheckpointConfig {
        operator: RoleModel {
            model: Some("other::claude-worker".into()),
            effort: None,
        },
        calls_per_check: Some(2),
        ..Default::default()
    }
    .save(&bench.data())
    .unwrap();
    let go = || Reply::Call("OperatorCheck", json!({"verdict":"continue","progress":true,"reason":"fine"}));
    bench.script(
        vec![start("make a file"), go(), Reply::Text("looked at it")],
        vec![
            Reply::Call("Bash", json!({"command":"echo one"})),
            Reply::Call("Bash", json!({"command":"echo two"})),
            Reply::Text("STATUS: done"),
        ],
    );
    bench.turn(false, "make a file").await;
    let operator = bench.fixture.of("claude-worker");
    assert_eq!(operator.len(), 3);
    assert!(operator[0].to_string().contains("You are the Operator now"));
    let supervisor = bench.fixture.of("gpt-supervisor");
    assert_eq!(supervisor.len(), 3);
    let text = supervisor[1].to_string();
    assert!(text.contains("echo two") && text.contains("2 model calls since the last check"), "{text}");
    let text = supervisor[2].to_string();
    assert!(text.contains("STATUS: done") && text.contains("says it is done"), "{text}");
    let task = bench.task();
    assert_eq!((task.status, task.calls_used), (TaskStatus::AwaitingCheck, 3));
}

/// The messages that named the roles are gone after a compaction.
#[tokio::test]
async fn a_compaction_keeps_the_task_and_the_role() {
    let bench = Bench::new(5).await;
    bench.script(
        vec![start("make a file"), Reply::Text("looked at it")],
        vec![
            Reply::Full("Bash", json!({"command":"echo big"})),
            Reply::Text("<summary>work so far</summary>"),
            Reply::Text("STATUS: done"),
        ],
    );
    bench.turn(false, "make a file").await;
    let operator = bench.fixture.of("worker-model");
    let last = operator.last().unwrap()["messages"].to_string();
    assert!(last.contains("work so far") && !last.contains("echo big"), "{last}");
    assert!(last.contains("You are the Operator now") && last.contains("C1: a.txt exists"), "{last}");
    assert_eq!(bench.task().calls_used, 2);
}

#[tokio::test]
async fn without_checks_the_operator_works_until_it_stops() {
    let bench = Bench::new(None).await;
    let look = || Reply::Call("Bash", json!({"command":"echo step"}));
    let mut work: Vec<_> = (0..12).map(|_| look()).collect();
    work.push(Reply::Text("STATUS: done"));
    bench.script(vec![start("make a file"), Reply::Text("looked at it")], work);
    bench.turn(false, "make a file").await;
    let task = bench.task();
    assert_eq!((task.calls_used, task.checks.len()), (13, 1));
}
