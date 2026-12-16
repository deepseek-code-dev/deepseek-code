//! Full duplex transcripts, recorded against the last pre-extraction dcl.
//! Keep request IDs, every notification, errors, nulls and causal order.
use super::*;

pub(super) const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aY9sAAAAASUVORK5CYII=";

struct Wire {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    log: Vec<Value>,
    protocol: &'static str,
}

impl Wire {
    fn start(root: &Path, protocol: &'static str) -> Self {
        // codexHome echoes --data-dir literally; use the same root as project().
        let root = root.canonicalize().unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_dcl"))
            .arg("--data-dir")
            .arg(root.join("data"))
            .args(["--permission-mode", "ask", protocol])
            .env_remove("DCL_ACP_MODEL")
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
            log: Vec::new(),
            protocol,
        }
    }

    async fn send(&mut self, mut value: Value) {
        if self.protocol == "acp" {
            value["jsonrpc"] = json!("2.0");
        }
        self.input
            .write_all(format!("{value}\n").as_bytes())
            .await
            .unwrap();
        self.log.push(json!({"client": value}));
    }

    async fn until(&mut self, key: &str, expected: Value) -> Value {
        loop {
            let line = tokio::time::timeout(Duration::from_secs(60), self.output.next_line())
                .await
                .unwrap_or_else(|_| panic!("waiting for {key}={expected}: {:?}", self.log))
                .unwrap()
                .expect("unexpected EOF");
            let value: Value = serde_json::from_str(&line).unwrap();
            self.log.push(json!({"server": value}));
            if value[key] == expected {
                return value;
            }
            assert!(value.get("id").is_none(), "unexpected RPC: {value}");
        }
    }

    async fn call(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(json!({"id":id,"method":method,"params":params}))
            .await;
        self.until("id", json!(id)).await
    }

    async fn check(mut self, root: &Path) {
        drop(self.input);
        tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(line) = self.output.next_line().await.unwrap() {
                self.log
                    .push(json!({"server":serde_json::from_str::<Value>(&line).unwrap()}));
            }
            assert!(self.child.wait().await.unwrap().success());
        })
        .await
        .unwrap();
        let name = format!("{}.jsonl", self.protocol);
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sessions_misc/sdk/golden");
        let expected = std::fs::read_to_string(fixtures.join(&name)).unwrap();
        let capture = std::env::var_os("DCL_PROTOCOL_CAPTURE_DIR").map(std::path::PathBuf::from);
        if let Some(dir) = &capture {
            assert_ne!(
                dir.canonicalize().unwrap(),
                fixtures.canonicalize().unwrap()
            );
            std::fs::write(dir.join(format!("raw-{name}")), lines(&self.log)).unwrap();
        }
        // The cancelled approval waiter and the turn finish on independent tasks.
        // Keep both messages, but canonicalize that one race within the interrupt.
        if self.protocol == "app-server" {
            let resolved = self
                .log
                .iter()
                .position(|v| {
                    v["server"]["method"] == "serverRequest/resolved"
                        && v["server"]["params"]["requestId"] == 2
                })
                .unwrap();
            let start = self
                .log
                .iter()
                .position(|v| v["server"]["id"] == 15)
                .unwrap();
            let end = self
                .log
                .iter()
                .position(|v| v["client"]["id"] == 16)
                .unwrap();
            assert!((start + 1..end).contains(&resolved));
            self.log[start + 1..=resolved].rotate_right(1);
        }
        let mut ids = Vec::new();
        let root = root.canonicalize().unwrap();
        for frame in &mut self.log {
            frame.sort_all_objects();
            normalize(frame, &root.to_string_lossy(), &mut ids);
        }
        let actual = lines(&self.log);
        if let Some(dir) = capture {
            std::fs::write(dir.join(&name), &actual).unwrap();
        }
        for (i, (got, want)) in actual.lines().zip(expected.lines()).enumerate() {
            assert_eq!(got, want, "{} line {}", self.protocol, i + 1);
        }
        assert_eq!(actual.lines().count(), expected.lines().count());
    }
}

fn lines(frames: &[Value]) -> String {
    frames.iter().map(|v| format!("{v}\n")).collect()
}

fn normalize(value: &mut Value, root: &str, ids: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                if matches!(
                    key.as_str(),
                    "createdAt"
                        | "updatedAt"
                        | "startedAt"
                        | "completedAt"
                        | "startedAtMs"
                        | "completedAtMs"
                        | "durationMs"
                ) && v.is_number()
                {
                    *v = json!(0);
                } else if key == "platformOs" || key == "platformFamily" {
                    assert_eq!(
                        v,
                        if key == "platformOs" {
                            std::env::consts::OS
                        } else {
                            std::env::consts::FAMILY
                        }
                    );
                    *v = json!("$PLATFORM");
                } else if matches!(key.as_str(), "cliVersion" | "version" | "userAgent") {
                    *v = json!(v
                        .as_str()
                        .unwrap()
                        .replace(env!("CARGO_PKG_VERSION"), "$VERSION"));
                } else {
                    normalize(v, root, ids);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize(item, root, ids);
            }
        }
        Value::String(text) => {
            if text.starts_with(root) {
                *text = text.replace(root, "$ROOT").replace('\\', "/");
            }
            // Preserve correlations, including live item IDs derived from a turn ID.
            let offset = if text.starts_with("inv-") { 4 } else { 0 };
            if let Some(id) = text
                .get(offset..offset + 36)
                .filter(|s| uuid::Uuid::parse_str(s).is_ok())
            {
                let index = ids.iter().position(|s| s == id).unwrap_or_else(|| {
                    ids.push(id.to_owned());
                    ids.len() - 1
                });
                text.replace_range(offset..offset + 36, &format!("$id{index}"));
            }
        }
        _ => {}
    }
}

#[tokio::test]
async fn app_server_jsonl() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::RepeatShellApproval).await;
    acp::write_provider_with_vision(root.path(), &server.url, true);
    let cwd = acp::project(root.path());
    let mut rpc = Wire::start(root.path(), "app-server");
    rpc.call(
        10,
        "initialize",
        json!({"clientInfo":{"name":"test","version":"0"}}),
    )
    .await;
    rpc.send(json!({"method":"initialized"})).await;
    let start = rpc
        .call(
            11,
            "thread/start",
            json!({"cwd":cwd,"approvalPolicy":"untrusted"}),
        )
        .await;
    let id = &start["result"]["thread"]["id"];
    let turn = rpc
        .call(
            12,
            "turn/start",
            json!({"threadId":id,"input":[{"type":"text","text":"run it"}]}),
        )
        .await;
    let approval = rpc
        .until("method", json!("item/commandExecution/requestApproval"))
        .await;
    rpc.call(13, "turn/steer", json!({"threadId":id,"expectedTurnId":turn["result"]["turn"]["id"],"input":[{"type":"text","text":"golden-steer"}]})).await;
    rpc.send(json!({"id":approval["id"],"result":{"decision":"accept"}}))
        .await;
    rpc.until("method", json!("turn/completed")).await;
    assert!(Path::new(&cwd).join("repeat-shell.txt").exists());
    rpc.call(
        14,
        "turn/start",
        json!({"threadId":id,"input":[{"type":"text","text":"interrupt me"}]}),
    )
    .await;
    rpc.until("method", json!("item/commandExecution/requestApproval"))
        .await;
    rpc.call(15, "turn/interrupt", json!({"threadId":id})).await;
    let done = rpc.until("method", json!("turn/completed")).await;
    assert_eq!(done["params"]["turn"]["status"], "interrupted");
    if !rpc
        .log
        .iter()
        .any(|v| v["server"]["params"]["requestId"] == 2)
    {
        rpc.until("method", json!("serverRequest/resolved")).await;
    }
    rpc.call(16, "thread/resume", json!({"threadId":id})).await;
    rpc.call(17, "turn/start", json!({"threadId":id,"input":[{"type":"text","text":"look"},{"type":"image","url":format!("data:image/png;base64,{PNG}")}]})).await;
    rpc.until("method", json!("turn/completed")).await;
    rpc.call(18, "turn/interrupt", json!({"threadId":id})).await;
    rpc.call(19, "unknown", json!({})).await;
    rpc.check(root.path()).await;
    let requests = server.fixture.requests.lock().unwrap();
    assert!(requests[1]["messages"].to_string().contains("golden-steer"));
    assert!(requests[3]["messages"].to_string().contains(PNG));
}

#[tokio::test]
async fn acp_jsonl() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(false, Mode::RepeatShellApproval).await;
    acp::write_provider(root.path(), &server.url);
    let cwd = acp::project(root.path());
    let mut rpc = Wire::start(root.path(), "acp");
    rpc.call(
        10,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":{}}),
    )
    .await;
    let start = rpc
        .call(11, "session/new", json!({"cwd":cwd,"mcpServers":[]}))
        .await;
    let id = &start["result"]["sessionId"];
    let prompt = |n, text: &str| json!({"id":n,"method":"session/prompt","params":{"sessionId":id,"prompt":[{"type":"text","text":text}]}});
    rpc.send(prompt(12, "run it")).await;
    let approval = rpc
        .until("method", json!("session/request_permission"))
        .await;
    rpc.call(13, "session/steer", json!({"sessionId":id})).await;
    rpc.send(json!({"id":approval["id"],"result":{"outcome":{"outcome":"selected","optionId":"allow_once"}}})).await;
    rpc.until("id", json!(12)).await;
    assert!(Path::new(&cwd).join("repeat-shell.txt").exists());
    rpc.send(prompt(14, "interrupt me")).await;
    rpc.until("method", json!("session/request_permission"))
        .await;
    rpc.send(json!({"method":"session/cancel","params":{"sessionId":id}}))
        .await;
    let done = rpc.until("id", json!(14)).await;
    assert_eq!(done["result"]["stopReason"], "cancelled");
    rpc.call(
        15,
        "session/load",
        json!({"cwd":cwd,"sessionId":id,"mcpServers":[]}),
    )
    .await;
    rpc.call(
        16,
        "session/prompt",
        json!({"sessionId":id,"prompt":[{"type":"image","mimeType":"image/png","data":PNG}]}),
    )
    .await;
    rpc.send(prompt(17, "continue")).await;
    rpc.until("id", json!(17)).await;
    rpc.check(root.path()).await;
}
