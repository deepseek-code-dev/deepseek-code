use super::*;
use crate::{
    native_engine::provider_runtime::{stream_body, ProviderStream},
    performance::{AttemptBudget, AttemptCounter, RequestFailure},
};
use futures::TryStreamExt;

#[path = "../../../tests/support/codex_server.rs"]
mod mock;
use mock::{answer, completed, tool, Server};

#[test]
fn extension_must_match_the_offer() {
    let mut headers = header::HeaderMap::new();
    assert_eq!(negotiated(&headers, true).unwrap(), None);
    for invalid in [
        "permessage-deflate, other",
        "permessage-deflate; client_no_context_takeover; client_no_context_takeover",
        "permessage-deflate; client_max_window_bits=8",
        "permessage-deflate; unknown",
    ] {
        headers.insert(header::SEC_WEBSOCKET_EXTENSIONS, invalid.parse().unwrap());
        assert!(negotiated(&headers, true).is_err());
    }
    headers.insert(
        header::SEC_WEBSOCKET_EXTENSIONS,
        DEFLATE_OFFER.parse().unwrap(),
    );
    assert!(negotiated(&headers, false).is_err());
    let codec = negotiated(&headers, true).unwrap().unwrap();
    assert!(codec.compress_no_context_takeover && !codec.decompress_no_context_takeover);
    headers.append(
        header::SEC_WEBSOCKET_EXTENSIONS,
        DEFLATE_OFFER.parse().unwrap(),
    );
    assert!(negotiated(&headers, true).is_err());
}

#[tokio::test]
async fn compression_defaults_on_and_switching_off_replaces_idle_socket() {
    let server = Server::start(None, vec![answer(), answer()]).await;
    let root = tempfile::tempdir().unwrap();
    let options = RequestOptions::from_root(root.path(), Some("session"), "main");
    let p = provider(&server);
    assert!(run(&p, &options, body()).await.contains("FINAL_ANSWER"));
    crate::data_layout::write_config_file(
        root.path().join("config/settings.json"),
        r#"{"responsesWebSocketCompression":false}"#,
    )
    .unwrap();
    assert!(run(&p, &options, body()).await.contains("FINAL_ANSWER"));
    let log = server.log.lock().unwrap();
    assert_eq!(log.gets.len(), 2);
    assert_eq!(log.gets[0][header::SEC_WEBSOCKET_EXTENSIONS], DEFLATE_OFFER);
    assert!(!log.gets[1].contains_key(header::SEC_WEBSOCKET_EXTENSIONS));
    assert_eq!(log.sends[1].socket, Some(2));
}

#[tokio::test]
async fn compressed_create_and_reply_with_ping() {
    use tokio_tungstenite::tungstenite::handshake::server::{
        Request as Get, Response as Switching,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/responses", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_hdr_async(tcp, |req: &Get, mut res: Switching| {
            assert_eq!(
                req.headers()[header::SEC_WEBSOCKET_EXTENSIONS],
                DEFLATE_OFFER
            );
            res.headers_mut().insert(
                header::SEC_WEBSOCKET_EXTENSIONS,
                "permessage-deflate; client_no_context_takeover; server_no_context_takeover"
                    .parse()
                    .unwrap(),
            );
            Ok(res)
        })
        .await
        .unwrap();
        let mut first = [0; 1];
        ws.get_mut().peek(&mut first).await.unwrap();
        assert_eq!(first[0], 0xc1);
        let config = WebSocketConfig::default().deflate(Some(DeflateConfig {
            compress_no_context_takeover: true,
            decompress_no_context_takeover: true,
            ..Default::default()
        }));
        let mut peer =
            WebSocketStream::from_raw_socket(ws.get_mut(), Role::Server, Some(config)).await;
        let text = peer.next().await.unwrap().unwrap().into_text().unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["tools"][0]["description"], "abc".repeat(4096));
        assert_eq!(value["previous_response_id"], "resp_1");
        peer.send(Message::Ping(vec![42].into())).await.unwrap();
        assert_eq!(
            peer.next().await.unwrap().unwrap(),
            Message::Pong(vec![42].into())
        );
        peer.send(Message::Text(r#"{"type":"response.completed"}"#.into()))
            .await
            .unwrap();
    });
    let request = reqwest::Client::new().post(url).build().unwrap();
    let Open::Connected(mut connection) = upgrade(&request, true).await.unwrap() else {
        panic!()
    };
    let value = json!({"type":"response.create","previous_response_id":"resp_1",
        "tools":[{"description":"abc".repeat(4096)}]});
    connection
        .socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
    assert!(matches!(
        read(&mut connection.socket).await.unwrap(),
        Frame::Heartbeat
    ));
    assert!(
        matches!(read(&mut connection.socket).await.unwrap(), Frame::Event(v) if v["type"] == "response.completed")
    );
    server.await.unwrap();
}

fn provider(server: &Server) -> ResolvedProvider {
    ResolvedProvider {
        provider: serde_json::from_value(
            json!({"id":"test","name":"test","api_format":"openai","builtin_id":"openai",
            "base_url":server.base,"api_key":"fixture-only","enabled":true,"models":[]}),
        )
        .unwrap(),
        model: serde_json::from_value(json!({"id":"gpt-5.4","name":"fixture","enabled":true,
            "api":"openai-codex-responses","supports_web_search":false}))
        .unwrap(),
    }
}

fn body() -> Value {
    json!({"model":"gpt-5.4","stream":true,"store":false,"instructions":"stable","tools":[],
        "input":[{"type":"message","role":"user","content":"hello"}]})
}

fn opts() -> RequestOptions {
    RequestOptions::for_session(Some("session"))
}

async fn start(
    p: &ResolvedProvider,
    options: &RequestOptions,
    body: Value,
    max: u32,
) -> Result<(ProviderStream, AttemptCounter)> {
    stream_body(
        p,
        body,
        "user",
        false,
        256,
        None,
        options,
        reqwest::Client::new(),
        AttemptBudget::new(max),
    )
    .await
}

async fn run(p: &ResolvedProvider, options: &RequestOptions, body: Value) -> String {
    let (stream, count) = start(p, options, body, 1).await.unwrap();
    let chunks = stream.try_collect::<Vec<_>>().await.unwrap().concat();
    assert_eq!(count.attempts(), Some(1));
    assert!(chunks.ends_with("data: [DONE]\n\n"));
    chunks
}

#[tokio::test]
async fn tool_loop_exact_delta_and_http_parity() {
    let steps = vec![tool(0), answer()];
    let server = Server::start(None, [steps.clone(), steps].concat()).await;
    let options = opts();
    let p = provider(&server);
    let mut next = body();
    let input = next["input"].as_array_mut().unwrap();
    input.extend(tool(0)[3]["response"]["output"].as_array().unwrap().clone());
    let delta = json!({"type":"function_call_output","call_id":"call_0","output":"proof"});
    input.push(delta.clone());
    let a = run(&p, &options, body()).await;
    let b = run(&p, &options, next.clone()).await;
    assert!(
        a.contains("call_0") && a.contains("opaque_0") && a.contains("\"completion_tokens\":7"),
        "{a}"
    );
    assert!(b.contains("FINAL_ANSWER"));
    let temp = tempfile::tempdir().unwrap();
    crate::data_layout::write_config_file(
        temp.path().join("config/settings.json"),
        r#"{"responsesTransport":"http"}"#,
    )
    .unwrap();
    let http = RequestOptions::from_root(temp.path(), Some("session"), "main");
    assert_eq!(a, run(&p, &http, body()).await);
    assert_eq!(b, run(&p, &http, next.clone()).await);
    let log = server.log.lock().unwrap();
    assert_eq!(log.gets.len(), 1);
    assert_eq!(log.gets[0]["authorization"], "Bearer fixture-only");
    assert_eq!(
        log.gets[0]["openai-beta"],
        "responses_websockets=2026-02-06"
    );
    assert_eq!(log.gets[0]["x-dcl-session-id"], "session");
    assert_eq!(log.sends[0].socket, Some(1));
    assert!(log.sends[0].body.get("stream").is_none());
    assert_eq!(log.sends[0].body["type"], "response.create");
    assert_eq!(log.sends[1].socket, Some(1));
    assert_eq!(log.sends[1].body["previous_response_id"], "resp_0");
    assert_eq!(log.sends[1].body["input"], json!([delta]));
    assert_eq!(log.sends[2].socket, None);
    assert_eq!(log.sends[3].body, next);
    assert!(log.sends[1].bytes < log.sends[3].bytes);
}

#[test]
fn normalization_does_not_hide_edited_calls_or_reasoning() {
    let output = tool(0)[3]["response"]["output"].as_array().unwrap().clone();
    let previous = Previous {
        body: body(),
        id: "r".into(),
        output: output.clone(),
    };
    let mut next = body();
    next["input"].as_array_mut().unwrap().extend(output);
    for key in ["id", "status"] {
        next["input"][2].as_object_mut().unwrap().remove(key);
    }
    assert!(previous.delta(&next).unwrap().is_empty());
    for (index, key) in [
        (2, "call_id"),
        (2, "name"),
        (2, "arguments"),
        (2, "status"),
        (2, "id"),
        (2, "other"),
        (1, "id"),
        (1, "encrypted_content"),
        (1, "summary"),
    ] {
        let mut edited = next.clone();
        edited["input"][index][key] = json!("different");
        assert!(previous.delta(&edited).is_err(), "{key}");
    }
    next["input"][0]["content"] = json!("edited");
    assert!(previous.delta(&next).is_err());
}

#[tokio::test]
async fn properties_model_and_credentials_force_full() {
    let server = Server::start(None, vec![vec![completed("r", json!([]))]; 6]).await;
    let options = opts();
    let mut p = provider(&server);
    let mut current = body();
    for i in 0..6 {
        match i {
            1 => current["tools"] = json!([{"name":"new"}]),
            2 => current["instructions"] = json!("different"),
            3 => {
                p.model.id = "gpt-5.5".into();
                current["model"] = json!(p.model.id);
            }
            4 => p.provider.api_key = "rotated".into(),
            5 => p.provider.api_key = "fixture-only".into(),
            _ => (),
        }
        run(&p, &options, current.clone()).await;
    }
    let log = server.log.lock().unwrap();
    assert_eq!(log.gets.len(), 4);
    assert_eq!(log.gets[2]["authorization"], "Bearer rotated");
    for send in &log.sends {
        assert_eq!(send.body["input"], body()["input"]);
        assert!(send.body.get("previous_response_id").is_none());
    }
}

#[tokio::test]
async fn auxiliary_and_buffered_requests_only_post() {
    let server = Server::start(None, vec![answer(); 6]).await;
    let p = provider(&server);
    for kind in ["title", "suggestion", "compaction", "classifier", "search"] {
        run(&p, &opts().with_purpose(kind), body()).await;
    }
    let mut buffered = body();
    buffered["stream"] = json!(false);
    run(&p, &opts(), buffered).await;
    let log = server.log.lock().unwrap();
    assert!(log.gets.is_empty());
    assert_eq!(log.sends.len(), 6);
}

#[tokio::test]
async fn upgrade_refusal_or_immediate_close_falls_back_once_per_endpoint() {
    for status in [Some(404), Some(405), Some(426), Some(502), Some(0), None] {
        let mut steps = vec![answer(), answer()];
        if status.is_none() {
            steps.insert(0, vec![json!("close")]);
        }
        let server = Server::start(status, steps).await;
        let mut p = provider(&server);
        p.model.api = Some("openai-responses".into());
        let before = std::time::Instant::now();
        let a = opts();
        let b = RequestOptions::for_session(Some("other"));
        let (one, two) = tokio::join!(run(&p, &a, body()), run(&p, &b, body()));
        assert!(one.contains("FINAL_ANSWER") && two.contains("FINAL_ANSWER"));
        let elapsed = before.elapsed();
        eprintln!("refusal {status:?} + two POSTs: {elapsed:?}");
        assert!(elapsed < Duration::from_secs(1));
        let log = server.log.lock().unwrap();
        assert_eq!(log.gets.len(), 1, "{status:?}");
        assert_eq!(
            log.sends
                .iter()
                .filter(|s| s.socket.is_none() && s.body == body())
                .count(),
            2
        );
    }
}

#[tokio::test]
async fn protocol_errors_before_turn_fall_back_but_model_errors_do_not() {
    assert!(model_rejection(br#"{"error":{"code":"model_not_found"}}"#));
    assert!(model_rejection(br#"{"error":{"param":"model"}}"#));
    assert!(!model_rejection(br#"{"error":{"code":"not_found"}}"#));
    for frame in ["malformed", "binary"] {
        let server = Server::start(None, vec![vec![json!(frame)], answer()]).await;
        assert!(run(&provider(&server), &opts(), body())
            .await
            .contains("FINAL_ANSWER"));
        let log = server.log.lock().unwrap();
        assert_eq!(log.gets.len(), 1);
        assert_eq!(log.sends.len(), 2);
        assert_eq!(log.sends[1].socket, None);
        assert_eq!(log.sends[1].body, body());
    }
    let server = Server::start(
        None,
        vec![vec![
            json!({"status":404,"error":{"code":"model_not_found"}}),
        ]],
    )
    .await;
    let err = start(&provider(&server), &opts(), body(), 1)
        .await
        .err()
        .unwrap();
    assert_eq!(
        err.downcast_ref::<RequestFailure>().unwrap().status(),
        Some(404)
    );
    assert_eq!(server.log.lock().unwrap().sends.len(), 1);
}

#[tokio::test]
async fn refused_tcp_connect_uses_http_in_same_attempt() {
    let server = Server::start(None, vec![]).await;
    let p = provider(&server);
    drop(server);
    let options = opts();
    let err = start(&p, &options, body(), 1).await.err().unwrap();
    assert_eq!(
        err.downcast_ref::<RequestFailure>().unwrap().attempts(),
        Some(1)
    );
    let url = format!("{}/responses", p.provider.base_url)
        .parse()
        .unwrap();
    assert!(Probe::begin(capability::endpoint(&url, &p.model.id))
        .await
        .is_none());
}

#[tokio::test]
async fn handshake_and_wrapped_status_keep_retry_after_without_post() {
    for (handshake, code) in [
        (true, 401),
        (true, 402),
        (true, 403),
        (true, 429),
        (false, 429),
        (false, 400),
        (false, 503),
    ] {
        let event = json!({"type":"error","status":code,"error":{"code":"rate_limit_exceeded"},"headers":{"Retry-After":"3"}});
        let server = Server::start(
            handshake.then_some(code),
            vec![vec![json!({"type":"response.created"}), event]],
        )
        .await;
        let p = provider(&server);
        let options = opts();
        let mut req = Request::new(
            reqwest::Method::POST,
            format!("{}/responses", server.base).parse().unwrap(),
        );
        let response = open(&mut req, body(), &options, &p, None)
            .await
            .unwrap()
            .unwrap();
        let error = crate::performance::checked_response(response)
            .await
            .unwrap_err();
        let api = error
            .downcast_ref::<crate::performance::ApiError>()
            .unwrap();
        assert_eq!(api.status, code);
        assert_eq!(api.retry_after, Some(Duration::from_secs(3)));
        assert!(server
            .log
            .lock()
            .unwrap()
            .sends
            .iter()
            .all(|s| s.socket.is_some()));
    }
}

#[tokio::test]
async fn go_usage_limit_stops_wrapped_429_without_retry_or_provider_text() {
    let event = json!({"type":"error", "status":429, "headers":{"retry-after":"780"},
        "error":{"code":"GoUsageLimitError", "type":"GoUsageLimitError",
        "message":"OpenCode Go usage limit reached (monthly, resets in 13m). To keep going now, turn on Use balance at https://private.invalid/prompt"}});
    let server = Server::start(None, vec![vec![event], answer()]).await;
    let result = timeout(
        Duration::from_secs(5),
        start(&provider(&server), &opts(), body(), 2),
    )
    .await
    .expect("plan exhaustion must not wait for Retry-After");
    let err = result.err().expect("must not retry the rejected request");
    let failure = err.downcast_ref::<RequestFailure>().unwrap();
    assert_eq!(failure.class(), crate::performance::ErrorClass::Permanent);
    assert_eq!(failure.status(), Some(429));
    assert_eq!(failure.attempts(), Some(1));
    let diagnostic = failure.diagnostic();
    assert!(
        diagnostic.contains("monthly, resets in 13m"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("balance") && !diagnostic.contains("private"));
    assert_eq!(crate::performance::provider_message_for(&diagnostic), None);
    let log = server.log.lock().unwrap();
    assert_eq!(log.gets.len(), 1);
    assert_eq!(log.sends.len(), 1);
    assert!(log.sends[0].socket.is_some());
}

#[tokio::test]
async fn wrapped_429_retries_as_api_error_and_401_stops() {
    for code in [401, 429] {
        let event = json!({"type":"error","status":code,"error":{"message":"fixture"},"headers":{"retry-after":"0"}});
        let server = Server::start(None, vec![vec![event], answer()]).await;
        let result = start(&provider(&server), &opts(), body(), 2).await;
        if code == 401 {
            let err = result.err().unwrap();
            let failure = err.downcast_ref::<RequestFailure>().unwrap();
            assert_eq!(failure.status(), Some(401));
            assert_eq!(failure.attempts(), Some(1));
        } else {
            let (stream, count) = result.unwrap();
            assert!(stream
                .try_collect::<Vec<_>>()
                .await
                .unwrap()
                .concat()
                .contains("FINAL_ANSWER"));
            assert_eq!(count.attempts(), Some(2));
        }
        let log = server.log.lock().unwrap();
        assert_eq!(log.gets.len(), if code == 401 { 1 } else { 2 });
        assert!(log.sends.iter().all(|s| s.socket.is_some()));
    }
}

#[tokio::test]
async fn plain_reasoning_stops_a_continuation_only_for_a_model_that_encrypts() {
    for encrypts in [true, false] {
        let own = if encrypts {
            json!({"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"sealed"})
        } else {
            json!({"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":null,
                "content":[{"type":"reasoning_text","text":"own"}]})
        };
        let script = vec![vec![completed("resp", json!([own]))], answer()];
        let server = Server::start(None, script).await;
        let (options, p) = (opts(), provider(&server));
        let mut next = body();
        next["input"].as_array_mut().unwrap().push(
            json!({"type":"reasoning","summary":[{"type":"summary_text","text":"elsewhere"}]}),
        );
        run(&p, &options, next.clone()).await;
        let more = json!({"role":"user","content":"more"});
        let input = next["input"].as_array_mut().unwrap();
        input.extend([own, more.clone()]);
        run(&p, &options, next.clone()).await;
        let log = server.log.lock().unwrap();
        let sent = &log.sends[1].body;
        if encrypts {
            assert!(sent.get("previous_response_id").is_none());
            assert_eq!(sent["input"], next["input"]);
        } else {
            assert_eq!(sent["previous_response_id"], "resp");
            assert_eq!(sent["input"], json!([more]));
        }
    }
}

#[tokio::test]
async fn expired_connection_reissues_full_only_once_before_content() {
    for code in [
        "previous_response_not_found",
        "unsupported_persisted_item_context",
        "websocket_connection_limit_reached",
    ] {
        let error = json!({"type":"error","status":400,"error":{"code":code}});
        let server = Server::start(
            None,
            vec![
                vec![completed("resp", json!([]))],
                vec![json!({"type":"response.in_progress"}), error.clone()],
                answer(),
                vec![error.clone()],
                vec![error],
            ],
        )
        .await;
        let options = opts();
        let p = provider(&server);
        run(&p, &options, body()).await;
        let mut next = body();
        next["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"user","content":"more"}));
        assert!(run(&p, &options, next.clone())
            .await
            .contains("FINAL_ANSWER"));
        let err = start(&p, &options, body(), 1).await.err().unwrap();
        assert_eq!(
            err.downcast_ref::<RequestFailure>().unwrap().status(),
            Some(400)
        );
        let log = server.log.lock().unwrap();
        assert_eq!(log.gets.len(), 3);
        assert_eq!(log.sends.len(), 5);
        assert_eq!(log.sends[1].body["previous_response_id"], "resp");
        assert_eq!(log.sends[2].body["input"], next["input"]);
        assert_eq!(log.sends[2].socket, Some(2));
        assert!(log.sends[2].body.get("previous_response_id").is_none());
    }
}

#[tokio::test]
async fn prelude_close_spends_retry_but_content_never_replays() {
    let server = Server::start(
        None,
        vec![
            vec![json!({"type":"response.created"}), json!("close")],
            answer(),
        ],
    )
    .await;
    let (stream, count) = start(&provider(&server), &opts(), body(), 2).await.unwrap();
    assert!(stream
        .try_collect::<Vec<_>>()
        .await
        .unwrap()
        .concat()
        .contains("FINAL_ANSWER"));
    assert_eq!(count.attempts(), Some(2));
    assert_eq!(server.log.lock().unwrap().gets.len(), 2);
    for end in [
        json!("close"),
        json!({"type":"error","status":400,"error":{"code":"previous_response_not_found"}}),
    ] {
        let server = Server::start(
            None,
            vec![vec![
                json!({"type":"response.output_text.delta","delta":"once"}),
                end.clone(),
            ]],
        )
        .await;
        let (mut stream, count) = start(&provider(&server), &opts(), body(), 2).await.unwrap();
        assert!(stream.next().await.unwrap().unwrap().contains("once"));
        let error = stream.next().await.unwrap().unwrap_err();
        let failure = error.downcast_ref::<RequestFailure>().unwrap();
        assert_eq!(failure.as_json()["contentStarted"], true);
        if end.is_object() {
            assert_eq!(failure.status(), Some(400));
        }
        assert_eq!(count.attempts(), Some(1));
        assert_eq!(server.log.lock().unwrap().sends.len(), 1);
    }
}

#[tokio::test]
async fn proxy_loss_delivery_matrix() {
    for api in ["openai-codex-responses", "openai-responses"] {
        loss_matrix(api).await;
    }
}

async fn loss_matrix(api: &str) {
    let wrapped = json!({"type":"error","status":502,"error":{"code":"websocket_error","type":"server_error","message":"Upstream WebSocket closed"}});
    let limit = json!({"type":"error","status":400,"error":{"code":"websocket_connection_limit_reached","type":"invalid_request_error"}});
    let missing = json!({"type":"response.failed","status":400,"response":{"error":{"code":"previous_response_not_found","type":"invalid_request_error"}}});
    let cases = [
        ("before metadata", None, true),
        ("rate limits", None, true),
        ("metadata", None, true),
        ("only created", None, true),
        (
            "empty",
            Some(
                json!({"type":"response.output_item.added","item":{"type":"reasoning","content":[],"summary":[],"encrypted_content":"private"}}),
            ),
            true,
        ),
        ("created", None, true),
        ("encrypted", Some(tool(0)[1].clone()), true),
        ("completed tool", Some(tool(0)[2].clone()), false),
        (
            "summary",
            Some(json!({"type":"response.reasoning_summary_text.delta","delta":"visible"})),
            false,
        ),
        (
            "text",
            Some(json!({"type":"response.output_text.delta","delta":"visible"})),
            false,
        ),
        (
            "tool",
            Some(
                json!({"type":"response.output_item.added","item":{"type":"function_call","arguments":""}}),
            ),
            false,
        ),
    ];
    for incremental in [false, true] {
        for end in [
            &limit,
            &missing,
            &wrapped,
            &json!("close"),
            &json!("disconnect"),
        ] {
            let reset = end == &limit || end == &missing;
            for (kind, event, retry) in &cases {
                if !reset
                    && matches!(
                        *kind,
                        "before metadata" | "rate limits" | "metadata" | "only created"
                    )
                {
                    continue;
                }
                let label = format!("{api} {kind} {end} incremental={incremental}");
                let mut failed = vec![
                    json!({"type":"codex.rate_limits"}),
                    json!({"type":"codex.response.metadata","headers":{}}),
                    tool(1)[0].clone(),
                    json!({"type":"response.in_progress"}),
                ];
                failed.truncate(match *kind {
                    "before metadata" => 0,
                    "rate limits" => 1,
                    "metadata" => 2,
                    "only created" => 3,
                    _ => 4,
                });
                failed.extend(event.clone());
                failed.push(end.clone());
                let mut script = vec![failed, answer()];
                if incremental {
                    script.insert(0, tool(0));
                }
                let server = Server::start(None, script).await;
                let options = opts();
                let mut p = provider(&server);
                p.model.api = Some(api.into());
                let mut request = body();
                if incremental {
                    run(&p, &options, body()).await;
                    let input = request["input"].as_array_mut().unwrap();
                    input.extend(tool(0)[3]["response"]["output"].as_array().unwrap().clone());
                    input.push(
                        json!({"type":"function_call_output","call_id":"call_0","output":"proof"}),
                    );
                }
                let (stream, count) = start(&p, &options, request.clone(), 2).await.unwrap();
                let result = stream.try_collect::<Vec<_>>().await;
                assert_eq!(
                    count.attempts(),
                    Some(if *retry && !reset { 2 } else { 1 }),
                    "{label}: {result:?}"
                );
                let log = server.log.lock().unwrap();
                let offset = usize::from(incremental);
                assert_eq!(log.sends[offset].socket, Some(1), "{label}");
                assert_eq!(
                    log.sends.len(),
                    offset + if *retry { 2 } else { 1 },
                    "{label}"
                );
                assert_eq!(
                    log.sends[offset].body["previous_response_id"].is_string(),
                    incremental
                );
                if *retry {
                    assert!(result.unwrap().concat().contains("FINAL_ANSWER"));
                    let replacement = &log.sends[offset + 1];
                    assert_eq!(replacement.socket, Some(2), "{label}");
                    assert!(replacement.body.get("previous_response_id").is_none());
                    assert_eq!(replacement.body["input"], request["input"]);
                } else {
                    let failure = result.unwrap_err().downcast::<RequestFailure>().unwrap();
                    assert_eq!(failure.content_started(), Some(true), "{label}");
                    if end.is_object() {
                        assert_eq!(failure.status(), Some(if reset { 400 } else { 502 }));
                        assert_eq!(failure.class(), crate::performance::ErrorClass::Transient);
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn parked_close_and_expiry_are_distinct_in_request_records() {
    for reason in ["server_close", "idle_timeout"] {
        let mut first = answer();
        if reason == "server_close" {
            first.push(json!("close"));
        }
        let server = Server::start(None, vec![first, answer()]).await;
        let p = provider(&server);
        let dir = tempfile::tempdir().unwrap();
        let mut options = opts();
        options.recording = Some(crate::native_engine::request_recording::RecordingContext {
            root: dir.path().into(),
            parent_session_id: None,
        });
        run(&p, &options, body()).await;
        if reason == "idle_timeout" {
            tokio::time::pause();
            tokio::time::advance(KEEP_ALIVE + Duration::from_millis(1)).await;
            tokio::time::resume();
        }
        timeout(Duration::from_secs(3), async {
            while !options.codex_pool.sessions.lock().unwrap()["session"]
                .idle
                .as_ref()
                .unwrap()
                .checkout
                .is_closed()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        run(&p, &options, body()).await;
        let records = std::fs::read_dir(dir.path().join("diagnostics/request-records/session"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".meta.json"))
            .map(|e| serde_json::from_slice::<Value>(&std::fs::read(e.path()).unwrap()).unwrap())
            .collect::<Vec<_>>();
        let next = records.iter().find(|m| m["full_reason"] == reason).unwrap();
        let conn = &next["websocket_connection"];
        assert_eq!(conn["open_reason"], reason);
        assert_eq!(conn["reused"], false);
        assert!(conn["previous"]["idle_ms"].is_number());
        assert_ne!(conn["previous"]["id"], conn["id"]);
        assert!(records
            .iter()
            .any(|m| m["websocket_connection"]["id"] == conn["previous"]["id"]));
    }
}

#[tokio::test]
async fn connection_age_rotates_even_when_the_socket_stays_active() {
    let server = Server::start(None, vec![vec![completed("resp", json!([]))]; 16]).await;
    let p = provider(&server);
    let dir = tempfile::tempdir().unwrap();
    let mut options = opts();
    options.recording = Some(crate::native_engine::request_recording::RecordingContext {
        root: dir.path().into(),
        parent_session_id: None,
    });
    run(&p, &options, body()).await;
    // Keep the 5 minute idle timeout from masking the absolute age limit.
    for minutes in [4; 13].into_iter().chain([2, 1]) {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(minutes * 60)).await;
        tokio::time::resume();
        run(&p, &options, body()).await;
    }
    let log = server.log.lock().unwrap();
    assert_eq!(log.sends[14].socket, Some(1));
    assert_eq!(log.sends[14].body["previous_response_id"], "resp");
    assert_eq!(log.sends[15].socket, Some(2));
    assert_eq!(log.sends[15].body["input"], body()["input"]);
    assert!(log.sends[15].body.get("previous_response_id").is_none());
    let records = dir.path().join("diagnostics/request-records/session");
    assert!(std::fs::read_dir(records).unwrap().flatten().any(|entry| {
        entry.file_name().to_string_lossy().ends_with(".meta.json")
            && std::fs::read_to_string(entry.path())
                .unwrap()
                .contains("connection_age")
    }));
}

#[tokio::test]
async fn planned_resets_do_not_contribute_to_http_fallback() {
    let ended = vec![
        json!({"type":"codex.response.metadata"}),
        json!({"type":"error","status":400,"error":{"type":"invalid_request_error","code":"websocket_connection_limit_reached"}}),
    ];
    let server = Server::start(
        None,
        vec![ended.clone(), answer(), ended, answer(), answer()],
    )
    .await;
    let p = provider(&server);
    let options = opts();
    for _ in 0..3 {
        assert!(run(&p, &options, body()).await.contains("FINAL_ANSWER"));
    }
    let log = server.log.lock().unwrap();
    assert_eq!(
        log.sends.iter().map(|s| s.socket).collect::<Vec<_>>(),
        [Some(1), Some(2), Some(2), Some(3), Some(3)]
    );
}

#[tokio::test]
async fn proxy_loss_exhaustion_and_session_http_fallback() {
    for end in [
        json!({"type":"error","status":502,"error":{"code":"websocket_error"}}),
        json!("close"),
        json!("disconnect"),
    ] {
        let failed = vec![
            json!({"type":"codex.response.metadata"}),
            tool(0)[0].clone(),
            tool(0)[1].clone(),
            end.clone(),
        ];
        let server = Server::start(None, vec![failed.clone(), failed, answer(), answer()]).await;
        let options = opts();
        let p = provider(&server);
        let (stream, count) = start(&p, &options, body(), 2).await.unwrap();
        let failure = stream
            .try_collect::<Vec<_>>()
            .await
            .unwrap_err()
            .downcast::<RequestFailure>()
            .unwrap();
        assert_eq!(count.attempts(), Some(2), "{failure:?}");
        assert_eq!(failure.content_started(), Some(false));
        if end.is_object() {
            assert_eq!(failure.status(), Some(502));
            assert_eq!(failure.class(), crate::performance::ErrorClass::Transient);
        }
        run(&p, &options, body()).await;
        let mut other = options.clone();
        other.session_id = Some("separate".into());
        run(&p, &other, body()).await;
        let log = server.log.lock().unwrap();
        assert_eq!(
            log.sends.iter().map(|s| s.socket).collect::<Vec<_>>(),
            [Some(1), Some(2), None, Some(3)]
        );
    }
}

#[tokio::test]
async fn responses_retry_only_undelivered_output_within_budget() {
    for (api, websocket) in [
        ("openai-responses", false),
        ("openai-responses", true),
        ("openai-codex-responses", true),
    ] {
        for purpose in ["main", "subagent"] {
            for (kind, end, expected, success) in [
                ("created", "close", 2, true),
                ("reasoning", "close", 2, true),
                ("reasoning", "disconnect", 2, true),
                ("text", "disconnect", 1, false),
                ("tool", "disconnect", 1, false),
                ("exhausted", "close", 2, false),
            ] {
                let mut first = vec![tool(0)[0].clone()];
                if kind != "created" {
                    first.push(tool(0)[1].clone());
                }
                match kind {
                    "text" => first.push(json!({"type":"response.output_text.delta","delta":"partial"})),
                    "tool" => first.push(json!({"type":"response.output_item.added","item":{"type":"function_call","arguments":""}})),
                    _ => {}
                }
                first.push(json!(end));
                let second = if kind == "exhausted" {
                    first.clone()
                } else {
                    answer()
                };
                let server = Server::start(None, vec![first, second]).await;
                let mut p = provider(&server);
                p.model.api = Some(api.into());
                let options = RequestOptions::for_session(websocket.then_some("session"))
                    .with_purpose(purpose);
                let (mut stream, count) = start(&p, &options, body(), 2).await.unwrap();
                let mut output = String::new();
                let error = loop {
                    match stream.try_next().await {
                        Ok(Some(chunk)) => output.push_str(&chunk),
                        Ok(None) => break None,
                        Err(error) => break Some(error),
                    }
                };
                let label = format!("{api} {websocket} {purpose} {kind} {end}");
                assert_eq!(count.websocket(), websocket, "{label}");
                assert_eq!(count.attempts(), Some(expected), "{label}: {error:?}");
                assert_eq!(error.is_none(), success, "{label}: {error:?}");
                assert_eq!(output.contains("FINAL_ANSWER"), success, "{label}");
                assert_eq!(output.contains("partial"), kind == "text");
                assert_eq!(output.contains("response_content_started"), kind == "tool");
                assert!(!output.contains("opaque_0"));
                if let Some(error) = error {
                    let failure = error.downcast_ref::<RequestFailure>().unwrap();
                    assert_eq!(failure.attempts(), Some(expected));
                    assert_eq!(failure.content_started(), Some(kind != "exhausted"));
                }
                let log = server.log.lock().unwrap();
                assert_eq!(log.sends.len(), expected as usize);
                for send in &log.sends {
                    assert_eq!(send.socket.is_some(), websocket);
                    assert_eq!(send.body["input"], body()["input"]);
                    assert!(send.body.get("previous_response_id").is_none());
                }
            }
        }
    }
}

#[tokio::test]
async fn concurrent_children_and_same_session_checkouts_never_share() {
    for (same, api) in [
        (false, "openai-responses"),
        (false, "openai-codex-responses"),
        (true, "openai-responses"),
    ] {
        let parallel = |id| {
            vec![
                json!({"type":"response.created"}),
                json!("barrier"),
                completed(id, json!([])),
            ]
        };
        let server = Server::start(
            None,
            vec![parallel("left"), parallel("right"), answer(), answer()],
        )
        .await;
        let a = opts().with_purpose("subagent");
        let mut b = a.clone();
        if !same {
            b.session_id = Some("second-child".into());
        }
        let mut p = provider(&server);
        p.model.api = Some(api.into());
        timeout(Duration::from_secs(3), async {
            tokio::join!(run(&p, &a, body()), run(&p, &b, body()));
        })
        .await
        .expect("both children must stream concurrently");
        if !same {
            let followup = |session: &RequestOptions| {
                let mut request = body();
                request["input"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"role":"user","content":session.session_id}));
                request
            };
            tokio::join!(run(&p, &a, followup(&a)), run(&p, &b, followup(&b)));
        }
        let log = server.log.lock().unwrap();
        assert_eq!(log.gets.len(), 2);
        assert_ne!(log.sends[0].socket, log.sends[1].socket);
        for send in &log.sends[2..] {
            let index = send.socket.unwrap() - 1;
            let session = log.gets[index]["x-dcl-session-id"].to_str().unwrap();
            assert_eq!(
                send.body["input"],
                json!([{"role":"user","content":session}])
            );
            assert_eq!(
                send.body["previous_response_id"],
                if send.socket == log.sends[0].socket {
                    "left"
                } else {
                    "right"
                }
            );
        }
    }
}

#[tokio::test]
async fn silence_is_bounded_even_with_telemetry() {
    let server = Server::start(
        None,
        vec![
            vec![
                json!("ping"),
                json!({"type":"codex.response.metadata"}),
                json!({"type":"response.unknown.done"}),
                json!({"type":"heartbeat"}),
            ],
            answer(),
            answer(),
        ],
    )
    .await;
    let mut p = provider(&server);
    p.model.api = Some("openai-responses".into());
    let start = std::time::Instant::now();
    run(&p, &opts(), body()).await;
    let elapsed = start.elapsed();
    let next = std::time::Instant::now();
    run(&p, &opts(), body()).await;
    eprintln!(
        "silent + POST: {elapsed:?}; cached POST: {:?}",
        next.elapsed()
    );
    assert!((FIRST_EVENT..FIRST_EVENT + Duration::from_secs(1)).contains(&elapsed));
    assert!(next.elapsed() < Duration::from_secs(1));
    assert_eq!(server.log.lock().unwrap().gets.len(), 1);
}

#[tokio::test]
async fn decline_after_success_reposts_full_once_and_expires_per_model() {
    for api in ["openai-responses", "openai-codex-responses"] {
        let decline = json!({"type":"error","status":400,"error":{"code":"websocket_not_supported","fallback_id":"once"}});
        let server = Server::start(
            None,
            vec![
                tool(0),
                vec![decline.clone()],
                answer(),
                answer(),
                answer(),
                answer(),
                vec![json!({"type":"response.created"}), decline],
            ],
        )
        .await;
        let mut p = provider(&server);
        p.model.api = Some(api.into());
        let mut options = opts();
        let dir = tempfile::tempdir().unwrap();
        options.recording = Some(crate::native_engine::request_recording::RecordingContext {
            root: dir.path().into(),
            parent_session_id: None,
        });
        run(&p, &options, body()).await;
        let mut next = body();
        let input = next["input"].as_array_mut().unwrap();
        input.extend(tool(0)[3]["response"]["output"].as_array().unwrap().clone());
        input.push(json!({"type":"function_call_output","call_id":"call_0","output":"proof"}));
        run(&p, &options, next.clone()).await;
        run(&p, &opts(), body()).await;
        let mut other = p.clone();
        other.model.id = "another".into();
        let mut other_body = body();
        other_body["model"] = json!("another");
        run(&other, &opts(), other_body).await;
        tokio::time::pause();
        tokio::time::advance(capability::TTL + Duration::from_millis(1)).await;
        tokio::time::resume();
        run(&p, &options, next.clone()).await;
        // A decline after the proxy has released a Responses event is invalid.
        assert!(start(&p, &options, body(), 1).await.is_err());
        let log = server.log.lock().unwrap();
        assert_eq!(
            log.sends.iter().map(|s| s.socket).collect::<Vec<_>>(),
            [Some(1), Some(1), None, None, Some(2), Some(3), Some(3)]
        );
        assert_eq!(log.sends[1].body["previous_response_id"], "resp_0");
        assert_eq!(log.sends[2].body, next);
        assert_eq!(log.fallback_ids, [Some("once".into()), None]);
        assert_eq!(log.sends[5].body["input"], next["input"]);
        assert!(log.sends[5].body.get("previous_response_id").is_none());
        let records = std::fs::read_dir(dir.path().join("diagnostics/request-records/session"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".meta.json"))
            .map(|e| serde_json::from_slice::<Value>(&std::fs::read(e.path()).unwrap()).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 4);
        assert!(records.iter().any(|m| m["transport"] == "http"
            && m["websocket_fallback"] == "websocket_not_supported"
            && m["sends"][0]["websocket_connection"]["reused"] == true
            && m["sends"][0]["incremental"] == true
            && m["sends"][1]["transport"] == "http"));
    }
}

#[tokio::test]
async fn pong_and_large_message() {
    let text = "a".repeat(3 * 1024 * 1024);
    let server = Server::start(
        None,
        vec![vec![
            json!("ping"),
            json!({"type":"response.output_text.delta","delta":text}),
            json!("ping"),
            completed("r", json!([])),
        ]],
    )
    .await;
    let result = run(&provider(&server), &opts(), body()).await;
    assert!(result.contains(&text));
    assert_eq!(server.log.lock().unwrap().pongs, 2);
}

async fn wait_closed(server: &Server) {
    timeout(Duration::from_secs(3), async {
        while server.log.lock().unwrap().closed == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("server did not see disconnect");
}

#[tokio::test]
async fn cancellation_drop_and_parked_socket_lifetime() {
    for mode in ["reading", "tool", "session", "end", "idle"] {
        let server = Server::start(None, vec![answer()]).await;
        let options = opts();
        let p = provider(&server);
        if mode == "reading" {
            let (mut stream, _) = start(&p, &options, body(), 1).await.unwrap();
            stream.next().await.unwrap().unwrap();
            drop(stream);
        } else {
            run(&p, &options, body()).await;
            match mode {
                "session" => drop(options),
                "end" => options.codex_pool.end("session"),
                "tool" => drop(Turn::new(&options)),
                _ => {
                    tokio::time::pause();
                    tokio::time::advance(KEEP_ALIVE + Duration::from_millis(1)).await;
                    tokio::time::resume();
                }
            }
        }
        wait_closed(&server).await;
    }
}

#[tokio::test]
async fn buffered_tool_after_reasoning_outlives_short_websocket_idle() {
    let mut events = tool(0);
    events.insert(1, json!({"type":"response.reasoning_summary_text.delta","delta":"thinking"}));
    events.insert(3, json!("buffer_next_item"));
    let server = Server::start(None, vec![events]).await;
    let output = super::super::stream_retry::TEST_STREAM_IDLE
        .scope(Duration::from_secs(1), run(&provider(&server), &opts(), body()))
        .await;
    assert!(output.contains("Read"));
    assert!(server.log.lock().unwrap().sends[0].socket.is_some());
}

#[tokio::test]
async fn silent_body_hits_existing_ninety_second_idle_deadline() {
    let server = Server::start(
        None,
        vec![vec![
            json!({"type":"response.output_text.delta","delta":"start"}),
        ]],
    )
    .await;
    let (mut stream, count) = start(&provider(&server), &opts(), body(), 2).await.unwrap();
    assert!(stream.next().await.unwrap().unwrap().contains("start"));
    tokio::time::pause();
    let error = stream.next().await.unwrap().unwrap_err();
    tokio::time::resume();
    assert_eq!(
        error.downcast_ref::<RequestFailure>().unwrap().as_json()["cause"],
        "provider stream stalled for 90s without new bytes"
    );
    assert_eq!(count.attempts(), Some(1));
}
