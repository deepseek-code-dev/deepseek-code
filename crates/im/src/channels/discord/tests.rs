use super::*;
use crate::channel::{ActionButton, Attachment, AttachmentKind};
use axum::{
    body::Bytes,
    http::{HeaderMap, StatusCode},
    routing::{get, patch, post},
    Json, Router,
};
use futures::SinkExt;
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_tungstenite::{accept_async, tungstenite::Message, WebSocketStream};

async fn mock(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

fn identity() -> Router {
    Router::new().route(
        "/users/@me",
        get(|headers: HeaderMap| async move {
            let (status, body) = match headers["authorization"].to_str().unwrap() {
                "Bot fixture" => (
                    StatusCode::OK,
                    json!({"id":"11","username":"TestBot","bot":true}),
                ),
                "Bot person" => (
                    StatusCode::OK,
                    json!({"id":"11","username":"user","bot":false}),
                ),
                "Bot missing" => (StatusCode::OK, json!({"id":"11","bot":true})),
                _ => (
                    StatusCode::UNAUTHORIZED,
                    json!({"message":"rejected-secret"}),
                ),
            };
            (status, Json(body))
        }),
    )
}

fn channel(dir: &tempfile::TempDir, base: &str) -> DiscordChannel {
    DiscordChannel::local(
        Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap()),
        base,
    )
}

fn target() -> ChatTarget {
    ChatTarget {
        channel_id: "discord".into(),
        account_id: "11".into(),
        chat_id: "22".into(),
        thread_id: Some("33".into()),
    }
}

#[tokio::test]
async fn login_checks_identity_before_save_and_redacts_failures() {
    let dir = tempfile::tempdir().unwrap();
    let ch = channel(&dir, &mock(identity()).await);
    for invalid in ["", "person", "missing", "rejected-secret", "bad\nheader"] {
        let err = ch.login(invalid, None).await.unwrap_err().to_string();
        assert!(invalid.is_empty() || !err.contains(invalid));
        assert!(!ch.state.path().exists());
    }
    ch.login(" fixture\n", None).await.unwrap();
    let before = std::fs::read(ch.state.path()).unwrap();
    assert!(ch.login("rejected-secret", None).await.is_err());
    assert_eq!(before, std::fs::read(ch.state.path()).unwrap());
    let record = ImStateStore::open(ch.state.path())
        .unwrap()
        .get_account("discord", "11")
        .await
        .unwrap();
    assert_eq!(record.display_name.as_deref(), Some("TestBot"));
    assert_eq!(record.data["bot_token"], "fixture");
    assert!(!serde_json::to_string(&ch.status().await)
        .unwrap()
        .contains("fixture"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            ch.state.path().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    ch.disconnect().await.unwrap();
    assert!(ch.state.get_account("discord", "11").await.is_none());
}

#[test]
fn utf16_limits_keep_fences_balanced_and_short_blocks_whole() {
    let long = "🙂".repeat(1100);
    let block = format!("```rs\n{}\n```", "x".repeat(1000));
    let text = format!("{}\n{block}\n```js\n{long}\n```", "a".repeat(1400));
    let parts = outbound::split(&text, 2000);
    assert!(parts.iter().any(|s| s.contains(&block)));
    assert_eq!(parts.concat().matches('🙂').count(), 1100);
    assert_eq!(parts.concat().matches("```js").count(), 2);
    for part in parts {
        assert!(part.encode_utf16().count() <= 2000);
        assert_eq!(part.matches("```").count() % 2, 0);
    }
    assert_eq!(outbound::split("```rs\nx", 2000), ["```rs\nx```"]);
}

#[tokio::test]
async fn thread_send_retries_429_edits_types_and_uploads() {
    let dir = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    let app = identity()
        .route(
            "/channels/33/messages",
            post(move |headers: HeaderMap, body: Bytes| {
                let log = log.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bot fixture");
                    let mut log = log.lock().await;
                    log.push(String::from_utf8(body.to_vec()).unwrap());
                    if log.len() == 1 {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            Json(json!({"retry_after":0.04,"global":true})),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"id":"44","channel_id":"33","attachments":[{"id":"66"}]})),
                    )
                }
            }),
        )
        .route(
            "/channels/33/messages/44",
            patch(|Json(body): Json<Value>| async move {
                assert_eq!(body["content"], "done");
                Json(json!({"id":"44","channel_id":"33"}))
            }),
        )
        .route(
            "/channels/33/typing",
            post(|| async { StatusCode::NO_CONTENT }),
        );
    let ch = channel(&dir, &mock(app).await);
    ch.login("fixture", None).await.unwrap();
    let start = std::time::Instant::now();
    let mut msg = OutboundMessage::text("@everyone".repeat(250));
    msg.buttons.push(ActionButton {
        label: "Allow".into(),
        callback_data: "approve|req|allow".into(),
        primary: true,
        danger: false,
    });
    let receipt = ch.send(&target(), msg).await.unwrap();
    assert!(start.elapsed() >= Duration::from_millis(40));
    ch.edit(&target(), &receipt, OutboundMessage::text("done"))
        .await
        .unwrap();
    ch.set_typing(&target(), true).await.unwrap();
    for name in ["pic.png", "doc.txt"] {
        let path = dir.path().join(name);
        std::fs::write(&path, "fixture-content").unwrap();
        let file = Attachment {
            kind: AttachmentKind::from_path(&path),
            path,
            filename: name.into(),
            mime_type: None,
            transcript: None,
        };
        ch.send(
            &target(),
            OutboundMessage::attachment(file, Some("caption".into())),
        )
        .await
        .unwrap();
    }
    let log = requests.lock().await;
    assert_eq!(log.len(), 5);
    assert_eq!(log[0], log[1]);
    let last: Value = serde_json::from_str(&log[2]).unwrap();
    assert_eq!(last["allowed_mentions"]["parse"], json!([]));
    assert_eq!(
        last["components"][0]["components"][0]["custom_id"],
        "approve|req|allow"
    );
    for (body, name) in log[3..].iter().zip(["pic.png", "doc.txt"]) {
        for part in [
            "payload_json",
            "files[0]",
            name,
            "caption",
            "fixture-content",
        ] {
            assert!(body.contains(part));
        }
    }
}

#[tokio::test]
async fn transcript_post_enforces_nonce_and_reports_numeric_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let app = identity().route(
        "/channels/33/messages",
        post(|Json(body): Json<Value>| async move {
            assert_eq!(body["enforce_nonce"], true);
            assert_eq!(body["nonce"].as_str().unwrap().len(), 24);
            StatusCode::FORBIDDEN
        }),
    );
    let ch = channel(&dir, &mock(app).await);
    ch.login("fixture", None).await.unwrap();
    let mut msg = OutboundMessage::text("transcript");
    msg.delivery_nonce = ch.new_delivery_nonce();
    assert!(matches!(
        ch.send(&target(), msg).await,
        Err(ImError::HttpStatus(403))
    ));
}

#[tokio::test]
async fn rejects_bad_receipts_unsafe_targets_and_exhausted_retries() {
    let dir = tempfile::tempdir().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let requests = count.clone();
    let app = identity().route(
        "/channels/33/messages",
        post(move || {
            let n = requests.fetch_add(1, Ordering::SeqCst);
            async move {
                match n {
                    0 => (StatusCode::OK, Json(json!({"channel_id":"33"}))),
                    1 => (StatusCode::OK, Json(json!({"channel_id":"55", "id":"1"}))),
                    2 => (StatusCode::FORBIDDEN, Json(json!({"message":"fixture"}))),
                    _ => (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({"retry_after":0.01})),
                    ),
                }
            }
        }),
    );
    let ch = channel(&dir, &mock(app).await);
    ch.login("fixture", None).await.unwrap();
    for _ in 0..4 {
        let err = ch
            .send(&target(), OutboundMessage::text("ping"))
            .await
            .unwrap_err();
        assert!(!err.to_string().contains("fixture"));
    }
    let bad = ChatTarget {
        thread_id: Some("../bad".into()),
        ..target()
    };
    assert!(ch.send(&bad, OutboundMessage::text("ping")).await.is_err());
    assert_eq!(count.load(Ordering::SeqCst), 7);
}

type Socket = WebSocketStream<TcpStream>;
async fn push(ws: &mut Socket, value: Value) {
    ws.send(Message::Text(value.to_string())).await.unwrap();
}
async fn read(ws: &mut Socket) -> Value {
    let frame = ws.next().await.unwrap().unwrap();
    serde_json::from_str(frame.to_text().unwrap()).unwrap()
}
async fn handshake(listener: &TcpListener, op: u64) -> Socket {
    let mut ws = accept_async(listener.accept().await.unwrap().0)
        .await
        .unwrap();
    push(&mut ws, json!({"op":10,"d":{"heartbeat_interval":10000}})).await;
    let auth = read(&mut ws).await;
    assert_eq!(auth["op"], op);
    assert_eq!(auth["d"]["token"], "fixture");
    if op == 2 {
        assert_eq!(
            auth["d"]["intents"],
            if cfg!(feature = "discord-voice") {
                37505
            } else {
                37377
            }
        );
        push(
            &mut ws,
            json!({"op":0,"s":1,"t":"READY","d":{"session_id":"test","user":{"id":"11"}}}),
        )
        .await;
    } else {
        assert_eq!(auth["d"]["session_id"], "test");
        assert_eq!(auth["d"]["seq"], 4);
        push(&mut ws, json!({"op":0,"s":5,"t":"RESUMED","d":{}})).await;
    }
    ws
}

async fn next(rx: &mut mpsc::Receiver<InboundEvent>) -> InboundEvent {
    loop {
        let event = rx.recv().await.unwrap();
        if !matches!(event, InboundEvent::AuthStateChanged { .. }) {
            return event;
        }
    }
}

#[tokio::test]
async fn gateway_dm_mention_resume_thread_button_heartbeat_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let app = identity().route(
        "/interactions/90/local-only/callback",
        post(|headers: HeaderMap, Json(body): Json<Value>| async move {
            assert!(!headers.contains_key("authorization"));
            assert_eq!(body["type"], 6);
            StatusCode::NO_CONTENT
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut ch = channel(&dir, &mock(app).await);
    ch.gateway = format!("ws://{}", listener.local_addr().unwrap());
    ch.login("fixture", None).await.unwrap();
    let (tx, mut rx) = mpsc::channel(32);
    let stop = CancellationToken::new();
    let scenario = async {
        let mut ws = handshake(&listener, 2).await;
        push(
            &mut ws,
            json!({"op":0,"t":"GUILD_CREATE","s":2,"d":{"threads":[{"id":"33","parent_id":"22"}]}}),
        )
        .await;
        let mut msg = json!({"op":0,"t":"MESSAGE_CREATE","s":3,"d":{"id":"71","type":0,"channel_id":"55","author":{"id":"88"},"content":"DM"}});
        push(&mut ws, msg.clone()).await;
        let InboundEvent::Message(dm) = next(&mut rx).await else {
            panic!()
        };
        assert!(!dm.is_group && dm.text == "DM");
        assert!(ch.status().await.connected);
        msg["s"] = json!(4);
        msg["d"]["guild_id"] = json!("12");
        msg["d"]["channel_id"] = json!("22");
        msg["d"]["content"] = json!("<@11> hi");
        msg["d"]["mentions"] = json!([{"id":"11"}]);
        push(&mut ws, msg.clone()).await;
        let InboundEvent::Message(group) = next(&mut rx).await else {
            panic!()
        };
        assert!(group.mentioned_bot && group.text == "hi" && group.target.thread_id.is_none());
        drop(ws);
        let mut ws = handshake(&listener, 6).await;
        msg["s"] = json!(6);
        msg["d"]["channel_id"] = json!("33");
        push(&mut ws, msg).await;
        let InboundEvent::Message(thread) = next(&mut rx).await else {
            panic!()
        };
        assert_eq!(thread.target, target());
        push(&mut ws, json!({"op":1})).await;
        loop {
            let beat = read(&mut ws).await;
            assert_eq!(beat["op"], 1);
            push(&mut ws, json!({"op":11})).await;
            if beat["d"] == 6 {
                break;
            }
        }
        push(&mut ws,json!({"op":0,"t":"INTERACTION_CREATE","s":7,"d":{
            "id":"90","type":3,"token":"local-only","application_id":"11","channel_id":"33","guild_id":"12",
            "member":{"user":{"id":"88"}},"message":{"id":"44","author":{"id":"11"}},
            "data":{"component_type":2,"custom_id":"approve|req|allow"}
        }})).await;
        let InboundEvent::CardAction(action) = next(&mut rx).await else {
            panic!()
        };
        assert_eq!(action.target, target());
        assert_eq!(action.sender_id, "88");
        assert_eq!(action.callback_data, "approve|req|allow");
        stop.cancel();
    };
    let (result, ()) = timeout(Duration::from_secs(6), async {
        tokio::join!(ch.start(tx, stop.clone()), scenario)
    })
    .await
    .unwrap();
    result.unwrap();
    assert!(!ch.status().await.connected);
}

#[tokio::test]
async fn invalid_session_reidentifies_and_fatal_close_reports_intent_error() {
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut ch = channel(&dir, &mock(identity()).await);
    ch.gateway = format!("ws://{}", listener.local_addr().unwrap());
    ch.login("fixture", None).await.unwrap();
    let (tx, mut rx) = mpsc::channel(32);
    let stop = CancellationToken::new();
    let scenario = async {
        let mut first = handshake(&listener, 2).await;
        push(&mut first, json!({"op":9,"d":false})).await;
        let mut second = handshake(&listener, 2).await;
        second
            .close(Some(CloseFrame {
                code: 4014.into(),
                reason: "sensitive detail".into(),
            }))
            .await
            .unwrap();
        while let Some(event) = rx.recv().await {
            if let InboundEvent::AuthStateChanged {
                state: AuthState::Error { message },
                ..
            } = event
            {
                assert!(message.contains("4014") && !message.contains("sensitive"));
                assert!(!ch.status().await.connected);
                stop.cancel();
                return;
            }
        }
        panic!("no gateway failure reported");
    };
    let (result, ()) = timeout(Duration::from_secs(10), async {
        tokio::join!(ch.start(tx, stop.clone()), scenario)
    })
    .await
    .unwrap();
    result.unwrap();
}

#[tokio::test]
async fn cancelling_a_stalled_handshake_drops_the_socket() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut ch = channel(&dir, &mock(identity()).await);
    ch.gateway = format!("ws://{}", listener.local_addr().unwrap());
    ch.login("fixture", None).await.unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let stop = CancellationToken::new();
    let scenario = async {
        let mut ws = accept_async(listener.accept().await.unwrap().0)
            .await
            .unwrap();
        stop.cancel();
        assert!(!matches!(ws.next().await, Some(Ok(Message::Text(_)))));
    };
    let (result, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(ch.start(tx, stop.clone()), scenario)
    })
    .await
    .unwrap();
    result.unwrap();
}

#[cfg(feature = "discord-voice")]
mod voice;

#[cfg(not(feature = "discord-voice"))]
#[test]
fn default_channel_has_no_call_access() {
    let dir = tempfile::tempdir().unwrap();
    assert!(channel(&dir, "http://127.0.0.1").calls().is_none());
}

#[tokio::test]
async fn opens_a_thread_under_the_message_and_reports_a_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let app = identity()
        .route(
            "/channels/22/messages/71/threads",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bot fixture");
                assert_eq!(body, json!({"name":"notes","auto_archive_duration":1440}));
                Json(json!({"id":"71","type":11,"parent_id":"22"}))
            }),
        )
        .route(
            "/channels/22/messages/72/threads",
            post(|| async { (StatusCode::FORBIDDEN, Json(json!({"code":50013}))) }),
        );
    let ch = channel(&dir, &mock(app).await);
    ch.login("fixture", None).await.unwrap();
    let data = |id: &str, text: &str| {
        json!({"id":id,"type":0,"channel_id":"22","guild_id":"12","author":{"id":"88"},
            "content":format!("<@11> {text}"),"mentions":[{"id":"11"}]})
    };
    let message = |id: &str, text: &str| match DiscordChannel::message("11", &data(id, text)) {
        Some(InboundEvent::Message(msg)) => msg,
        other => panic!("{other:?}"),
    };
    let thread = ch.open_thread(&message("71", "join"), "notes").await.unwrap();
    assert_eq!((thread.chat_id.as_str(), thread.thread_id.as_deref()), ("22", Some("71")));
    assert!(matches!(
        ch.open_thread(&message("72", "join"), "notes").await,
        Err(ImError::HttpStatus(403))
    ));
    let answer = ch.guide(&message("73", "https://discord.gg/abc")).unwrap();
    assert!(answer.contains("client_id=11&"));
    assert!(ch.guide(&message("74", "hello")).is_none());
}
