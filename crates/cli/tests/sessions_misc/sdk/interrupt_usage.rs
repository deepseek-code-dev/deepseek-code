#[path = "../../../../runtime/tests/support/session_sql.rs"]
mod fixture_sql;
#[allow(dead_code)]
#[path = "../../../../runtime/tests/support/codex_server.rs"]
mod ws;
use super::*;
use fixture_sql::FixtureSql;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// Keep the first HTTP body open after reporting usage. Cancellation must finish
// the CLI turn without relying on provider EOF or a final request snapshot.
struct StreamingServer {
    url: String,
    stop: Arc<AtomicBool>,
    requests: Arc<AtomicUsize>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl StreamingServer {
    fn start(anthropic: bool, known: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(AtomicUsize::new(0));
        let (stopped, seen) = (stop.clone(), requests.clone());
        let thread = std::thread::spawn(move || {
            let mut held = Vec::<TcpStream>::new();
            'serve: while !stopped.load(Ordering::SeqCst) {
                let Ok((mut socket, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = std::io::BufReader::new(socket.try_clone().unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 {
                        continue 'serve;
                    }
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; length]).unwrap();
                let first = seen.fetch_add(1, Ordering::SeqCst) == 0;
                let mut frames = Vec::new();
                if anthropic {
                    let mut message = json!({"id":"partial", "model":"fixture", "role":"assistant", "content":[]});
                    if first && known {
                        message["usage"] = json!({"input_tokens":11,"output_tokens":0});
                    }
                    frames.push(json!({"type":"message_start","message":message}));
                    frames.push(json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}));
                    frames.push(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":if first {"partial"} else {"next reply"}}}));
                    if first && known {
                        for output in [1, 2, 2] {
                            frames.push(json!({"type":"message_delta","delta":{},"usage":{"output_tokens":output}}));
                        }
                        frames.push(json!({"type":"message_delta","delta":{},"usage":{"input_tokens":null,"output_tokens":null}}));
                    }
                    if !first {
                        frames.push(json!({"type":"content_block_stop","index":0}));
                        frames.push(json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":7,"output_tokens":1}}));
                        frames.push(json!({"type":"message_stop"}));
                    }
                } else {
                    frames.push(json!({"choices":[{"index":0,"delta":{"role":"assistant","content":if first {"partial"} else {"next reply"}},"finish_reason":null}]}));
                    if first && known {
                        for output in [1, 2, 2] {
                            frames.push(json!({"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":output,"total_tokens":11+output}}));
                        }
                        frames.push(json!({"choices":[],"usage":{"prompt_tokens":null,"completion_tokens":null,"total_tokens":null}}));
                    }
                    if !first {
                        frames.push(json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":1,"total_tokens":8}}));
                    }
                }
                let mut body = String::new();
                for frame in frames {
                    if anthropic {
                        body.push_str(&format!("event: {}\n", frame["type"].as_str().unwrap()));
                    }
                    body.push_str(&format!("data: {frame}\n\n"));
                }
                if !first && !anthropic {
                    body.push_str("data: [DONE]\n\n");
                }
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
                socket.write_all(body.as_bytes()).unwrap();
                if first {
                    held.push(socket);
                }
            }
        });
        Self {
            url,
            stop,
            requests,
            thread: Some(thread),
        }
    }
}

impl Drop for StreamingServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let result = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

async fn next(client: &mut Client, events: &mut Vec<Value>) -> Value {
    let line = tokio::time::timeout(Duration::from_secs(15), client.output.next_line())
        .await
        .unwrap()
        .unwrap()
        .expect("SDK exited before finalization");
    let event: Value = serde_json::from_str(&line).unwrap();
    events.push(event.clone());
    event
}

fn stored_requests(root: &Path, session: &str) -> Vec<Value> {
    let conn = fixture_sql::shard_connection(&root.join("data"), session).unwrap();
    let mut stmt = conn.prepare("SELECT m.turn_id,r.status,r.started_at_ms,r.ended_at_ms,r.input_tokens,r.output_tokens
        FROM deepseek_code_model_requests r JOIN deepseek_code_message_turns m ON m.message_id=r.message_id
        ORDER BY r.started_at_ms,r.rowid").unwrap();
    stmt.query_map([], |r| {
        Ok(json!({
            "turn": r.get::<_, String>(0)?, "status": r.get::<_, String>(1)?,
            "start": r.get::<_, i64>(2)?, "end": r.get::<_, Option<i64>>(3)?,
            "input": r.get::<_, Option<i64>>(4)?, "output": r.get::<_, Option<i64>>(5)?,
        }))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

#[tokio::test]
async fn interrupt_waiting_for_responses_websocket_preserves_completed_requests() {
    let root = tempfile::tempdir().unwrap();
    let server = ws::Server::start(None, vec![ws::answer(), ws::tool(0), vec![]]).await;
    std::fs::write(root.path().join("proof0.txt"), "proof").unwrap();
    deepseek_code_core::data_layout::write_config_file(root.path().join("data/config/providers.json"), json!([{
        "id":"fixture", "name":"Fixture", "base_url":server.base, "api_key":"fixture", "api_format":"openai", "builtin_id":"openai", "enabled":true,
        "models":[{"id":"gpt-5.4", "name":"Fixture", "api":"openai-codex-responses", "enabled":true, "context_window":128000, "max_tokens":4096, "supports_web_search":false}]
    }]).to_string()).unwrap();
    let mut client = Client::launch(
        root.path(),
        None,
        &["--provider", "fixture", "--model", "gpt-5.4"],
    );
    client.send(user("First turn")).await;
    let first = client.result().await;
    assert_eq!(first["turn"]["status"], "completed", "{first}");
    let session = first["session_id"].as_str().unwrap();
    let previous = stored_requests(root.path(), session);
    assert_eq!(previous.len(), 1);
    client.send(user("Read proof0.txt then wait")).await;
    tokio::time::timeout(Duration::from_secs(15), async {
        while server.log.lock().unwrap().sends.len() < 3 {
            tokio::select! {
                frame = client.next_frame() => assert_ne!(frame["type"], "result", "{frame}"),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {},
            }
        }
    })
    .await
    .expect("second model step did not reach the local WebSocket");
    client
        .send(
            json!({"type":"control_request","request_id":"stop","request":{"subtype":"interrupt"}}),
        )
        .await;
    let result = client.result().await;
    assert_eq!(result["turn"]["status"], "cancelled", "{result}");
    let (status, extra) = client.finish().await;
    assert!(!status.success() && extra.is_empty());
    let rows = stored_requests(root.path(), session);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0], previous[0]);
    assert_eq!(rows[1]["turn"], result["turn"]["turnId"]);
    assert_eq!(rows[1]["status"], "completed");
    assert!(rows[1]["end"].is_number());
    assert_eq!(rows[1]["output"], 7);
    assert_eq!(rows[2]["turn"], rows[1]["turn"]);
    assert_eq!(rows[2]["status"], "interrupted");
    assert!(rows[2]["end"].as_i64().unwrap() >= rows[2]["start"].as_i64().unwrap());
    assert!(rows[2]["input"].is_null() && rows[2]["output"].is_null());
    let log = server.log.lock().unwrap();
    assert_eq!(log.sends.len(), 3);
    assert!(log.sends.iter().all(|send| send.socket.is_some()));
}

// Stop a real managed job, then interrupt the *next* model request. Neither
// the later turn cancellation nor CLI shutdown should be what stops the job.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn interrupt_after_task_stop_preserves_both_outcomes() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("tree.sh"),
        "sh -c 'sleep 30 & echo $1 $$ $! > pids; wait' sh $$ &\nwait\n",
    )
    .unwrap();
    let (tx, mut requests) = tokio::sync::mpsc::channel(1);
    let app = Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let tx = tx.clone();
            async move {
                let (reply, rx) = tokio::sync::oneshot::channel::<String>();
                tx.send((body, reply)).await.unwrap();
                (
                    [("content-type", "text/event-stream")],
                    rx.await.unwrap_or_default(),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    write_responses_provider(
        root.path(),
        &format!("http://{}", listener.local_addr().unwrap()),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut client = Client::start_configured(
        root.path(),
        &[
            "--provider",
            "responses-fixture",
            "--model",
            "fixture-model",
            "--allowed-tools",
            "Bash(sh tree.sh)",
            "TaskStop",
        ],
    );
    let output = |body: &Value, id: &str| -> Value {
        let result = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["type"] == "function_call_output" && v["call_id"] == id)
            .unwrap();
        serde_json::from_str(result["output"].as_str().unwrap())
            .unwrap_or_else(|_| panic!("{result}"))
    };
    fn stat(pid: u32) -> Option<(u32, u32)> {
        let s = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => panic!("cannot inspect PID {pid}: {e}"),
        };
        let mut fields = s.rsplit_once(')').unwrap().1.split_whitespace();
        let state = fields.next().unwrap();
        let parent = fields.next().unwrap().parse().unwrap();
        let group = fields.next().unwrap().parse().unwrap();
        (state != "Z").then_some((parent, group))
    }
    client.send(user("Start and stop the fixture job")).await;
    let scenario = async {
        let (_, start) = requests.recv().await.unwrap();
        start
            .send(responses_tool_call(
                "start",
                "Bash",
                json!({"command":"sh tree.sh", "run_in_background":true}),
            ))
            .unwrap();
        let (body, stop) = requests.recv().await.unwrap();
        let task = output(&body, "start")["task_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let pids = loop {
            let pids = std::fs::read_to_string(root.path().join("pids"))
                .unwrap_or_default()
                .split_whitespace()
                .map(|v| v.parse::<u32>().unwrap())
                .collect::<Vec<_>>();
            if let [parent, child, leaf] = pids[..] {
                break [parent, child, leaf];
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        // The sandbox may launch a wrapper that owns the private group.
        let [parent, child, leaf] = pids;
        let cli = client.child.id().unwrap();
        let (launcher, group) = stat(parent).unwrap();
        assert_ne!(group, stat(cli).unwrap().1);
        if launcher == cli {
            assert_eq!(group, parent);
        }
        assert_eq!(stat(child), Some((parent, group)));
        assert_eq!(stat(leaf), Some((child, group)));
        stop.send(responses_tool_call(
            "stop",
            "TaskStop",
            json!({"task_id":task}),
        ))
        .unwrap();
        let (body, get) = requests.recv().await.unwrap();
        assert_eq!(output(&body, "stop")["cancellation_requested"], true);
        get.send(responses_tool_call(
            "get",
            "TaskGet",
            json!({"task_id":task,"block":true,"timeout":5000}),
        ))
        .unwrap();
        let (body, _pending) = requests.recv().await.unwrap();
        assert_eq!(output(&body, "get")["status"], "cancelled");
        assert!(pids.iter().all(|&pid| stat(pid).is_none()), "{pids:?}");
        client.send(json!({"type":"control_request","request_id":"cancel","request":{"subtype":"interrupt"}})).await;
        let result = client.result().await;
        assert_eq!(result["turn"]["status"], "cancelled", "{result}");
        let rows = stored_requests(root.path(), result["session_id"].as_str().unwrap());
        assert_eq!(rows.len(), 4);
        assert!(rows[..3].iter().all(|r| r["status"] == "completed"));
        assert_eq!(rows[3]["status"], "interrupted");
        assert!(rows[3]["end"].is_number());
    };
    tokio::time::timeout(Duration::from_secs(15), scenario)
        .await
        .expect("managed job or SDK interruption did not finish");
    server.abort();
    let (status, extra) = client.finish().await;
    assert!(!status.success() && extra.is_empty());
}

#[tokio::test]
async fn interrupt_preserves_reported_usage_and_finalizes_each_turn_once() {
    for anthropic in [false, true] {
        for known in [false, true] {
            let server = StreamingServer::start(anthropic, known);
            let root = tempfile::tempdir().unwrap();
            let format = if anthropic { "anthropic" } else { "openai" };
            let mut client = Client::launch(root.path(), Some((&server.url, format)), &[]);
            let mut events = Vec::new();
            client.send(user("Stream until interrupted")).await;
            loop {
                let event = next(&mut client, &mut events).await;
                assert_ne!(event["type"], "result", "{event}");
                if known {
                    let key = if anthropic {
                        "output_tokens"
                    } else {
                        "completion_tokens"
                    };
                    if event["type"] == "usage" && event["usage"][key] == 2 {
                        break;
                    }
                } else if event["type"] == "text" {
                    break;
                }
            }
            // A controlled interval belongs to the product's execution duration.
            tokio::time::sleep(Duration::from_millis(120)).await;
            client.send(json!({"type":"control_request","request_id":"stop","request":{"subtype":"interrupt"}})).await;
            let result = loop {
                let event = next(&mut client, &mut events).await;
                if event["type"] == "result" {
                    break event;
                }
            };
            assert_eq!(
                result["turn"]["status"], "cancelled",
                "{format} {known}: {result}"
            );
            assert_eq!(result["is_error"], true);
            assert_eq!(result["subtype"], "error_during_execution");
            assert!(result["duration_ms"].as_u64().unwrap() >= 120, "{result}");
            assert_eq!(result["num_requests"], 1);
            for key in [
                "total_cost_usd",
                "permission_denials",
                "structured_output",
                "stop_reason",
            ] {
                assert!(result.get(key).is_some(), "missing {key}: {result}");
            }
            if known {
                let (input, output) = if anthropic {
                    ("input_tokens", "output_tokens")
                } else {
                    ("prompt_tokens", "completion_tokens")
                };
                assert_eq!(result["usage"][input], 11, "{result}");
                assert_eq!(result["usage"][output], 2, "{result}");
                if !anthropic {
                    assert_eq!(result["usage"]["total_tokens"], 13);
                }
            } else {
                assert_eq!(result["usage"], json!({}));
            }
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e["type"] == "control_response"
                        && e["response"]["request_id"] == "stop")
                    .count(),
                1
            );
            let first_turn = result["turn"]["turnId"].clone();
            let session = result["session_id"].as_str().unwrap();
            let interrupted = stored_requests(root.path(), session);
            assert_eq!(interrupted.len(), 1);
            let request = &interrupted[0];
            assert_eq!(request["turn"], first_turn);
            assert_eq!(
                request["status"], "interrupted",
                "{format} {known}: {request}"
            );
            assert!(request["end"].as_i64().unwrap() >= request["start"].as_i64().unwrap());
            assert_eq!(request["input"], json!(known.then_some(11)));
            assert_eq!(request["output"], json!(known.then_some(2)));
            client.send(user("Continue normally")).await;
            let followup = loop {
                let event = next(&mut client, &mut events).await;
                if event["type"] == "result" {
                    break event;
                }
            };
            assert_eq!(followup["turn"]["status"], "completed", "{followup}");
            assert_eq!(followup["is_error"], false);
            assert_eq!(followup["result"], "next reply");
            let key = if anthropic {
                "input_tokens"
            } else {
                "prompt_tokens"
            };
            assert_eq!(followup["usage"][key], 7);
            let (status, extra) = client.finish().await;
            assert!(
                !status.success(),
                "an interrupted SDK session exits nonzero"
            );
            assert!(
                extra.is_empty(),
                "duplicate SDK terminal results: {extra:?}"
            );
            assert_eq!(server.requests.load(Ordering::SeqCst), 2);
            let requests = stored_requests(root.path(), session);
            assert_eq!(requests.len(), 2);
            assert_eq!(&requests[0], request);
            assert_eq!(requests[1]["status"], "completed");
            for result in [&result, &followup] {
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| e["type"] == "turn_timing"
                            && e["turn"]["turnId"] == result["turn"]["turnId"]
                            && e["turn"]["status"] != "running")
                        .count(),
                    1
                );
            }
            let paths =
                deepseek_code_core::runtime::RuntimePaths::new(root.path().join("data")).unwrap();
            let db = paths.open_database().unwrap();
            let rows = db.shard_sql(result["session_id"].as_str().unwrap(), |conn| {
                let mut stmt = conn.prepare("SELECT t.id,t.status,count(m.message_id) FROM deepseek_code_execution_turns t LEFT JOIN deepseek_code_message_turns m ON m.turn_id=t.id GROUP BY t.id")?;
                let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, u64>(2)?)))?.collect::<Result<Vec<_>, _>>()?;
                Ok::<_, anyhow::Error>(rows)
            });
            let rows = rows.unwrap().unwrap();
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|r| r.2 > 0));
            assert_eq!(
                rows.iter()
                    .find(|r| r.0 == first_turn.as_str().unwrap())
                    .unwrap()
                    .1,
                "cancelled"
            );
            let log = std::fs::read_to_string(
                paths
                    .data_dir
                    .join("diagnostics/logs/request-attempts")
                    .join(format!("{}.jsonl", result["session_id"].as_str().unwrap())),
            )
            .unwrap();
            let terminal: Vec<Value> = log
                .lines()
                .map(|l| serde_json::from_str::<Value>(l).unwrap())
                .filter(|e| e["type"] == "request_turn_end")
                .collect();
            assert_eq!(terminal.len(), 2);
            assert_eq!(
                terminal
                    .iter()
                    .filter(|e| e["turnId"] == first_turn && e["outcome"] == "cancelled")
                    .count(),
                1
            );
        }
    }
}
