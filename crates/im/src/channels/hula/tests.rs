use super::*;
use axum::{extract::Path, http::HeaderMap, routing::post, Json, Router};

#[test]
fn origin_never_forwards_credentials_to_insecure_or_ambiguous_urls() {
    for s in [
        "http://chat.example.org",
        "https://user@chat.example.org",
        "https://chat.example.org/x",
        "https://chat.example.org/?key=x",
    ] {
        assert!(origin(s).is_err());
    }
    assert_eq!(
        origin("https://chat.example.org/").unwrap(),
        "https://chat.example.org"
    );
}

async fn api(
    Path(method): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    if headers["authorization"] != "Bearer test-only" {
        return Json(json!({"code":401,"success":false}));
    }
    let data = match method.as_str() {
        "getMe" => json!({"botId":"42","ownerId":"7","roomId":"8","name":"Helper","latestId":"10"}),
        "getUpdates" => {
            assert_eq!(body["afterId"], "10");
            json!({"nextId":"16","updates":[
                {"messageId":"11","roomId":"8","senderId":"7","text":"hello","group":false,"mentioned":false},
                {"messageId":"12","roomId":"9","senderId":"5","text":"stranger","group":true,"mentioned":true},
                {"messageId":"13","roomId":"9","senderId":"7","text":"unrelated","group":true,"mentioned":false},
                {"messageId":"14","roomId":"9","senderId":"7","text":"wrong DM","group":false,"mentioned":false},
                {"messageId":"15","roomId":"9","senderId":"7","text":"group","group":true,"mentioned":true,"replyTo":"3"}
            ]})
        }
        "sendMessage" => {
            assert_eq!(body, json!({"roomId":"9","text":"ok","replyTo":null}));
            json!({"messageId":"17"})
        }
        _ => panic!("Unexpected method"),
    };
    Json(json!({"code":200,"success":true,"data":data}))
}

#[tokio::test]
async fn long_command_reply_respects_unicode_column_limit() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let (tx, mut rx) = mpsc::channel(3);
    let app = Router::new()
        .route("/api/im/anyUser/bot/{method}", post(api))
        .route(
            "/api/im/anyUser/bot/sendMessage",
            post(move |Json(body): Json<Value>| async move {
                tx.send(body["text"].as_str().unwrap().chars().count())
                    .await
                    .unwrap();
                Json(json!({"code":200,"success":true,"data":{"messageId":"17"}}))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
    let channel = HulaChannel::new(state).unwrap();
    channel.login(&server, "test-only", None).await.unwrap();
    let target = ChatTarget {
        channel_id: ID.into(),
        account_id: "42".into(),
        chat_id: "8".into(),
        thread_id: None,
    };
    channel
        .send(&target, OutboundMessage::text("🤖".repeat(1025)))
        .await
        .unwrap();
    assert_eq!((rx.try_recv().unwrap(), rx.try_recv().unwrap()), (1024, 1));
}

#[tokio::test]
async fn owner_only_poll_send_and_resume() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route("/api/im/anyUser/bot/{method}", post(api));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.json");
    let state = Arc::new(ImStateStore::open(&path).unwrap());
    let channel = HulaChannel::new(state.clone()).unwrap();
    assert!(matches!(
        channel.login(&server, "revoked", None).await,
        Err(ImError::AuthRequired(_))
    ));
    channel.login(&server, "test-only", None).await.unwrap();
    let record = state.get_account(ID, "42").await.unwrap();
    let (tx, mut rx) = mpsc::channel(10);
    channel.poll(&record, &tx).await.unwrap();
    let InboundEvent::Message(dm) = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(dm.text, "hello");
    let InboundEvent::Message(group) = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(group.quote_message_id.as_deref(), Some("3"));
    assert!(rx.try_recv().is_err());
    let receipt = channel
        .send(&group.target, OutboundMessage::text("ok"))
        .await
        .unwrap();
    assert_eq!(receipt.message_id, "17");
    channel.login(&server, "test-only", None).await.unwrap();
    assert_eq!(
        ImStateStore::open(path)
            .unwrap()
            .get_cursor(ID, "42")
            .await
            .as_deref(),
        Some("16")
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    channel.start(tx, cancel).await.unwrap();
    channel.disconnect().await.unwrap();
    assert!(channel
        .send(&group.target, OutboundMessage::text("no"))
        .await
        .is_err());
}
