use super::*;
use crate::channel::{ActionButton, Attachment, AttachmentKind};
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Redirect;
use axum::{routing::post, Json, Router};
use tokio::net::TcpListener;

fn target() -> ChatTarget {
    ChatTarget {
        channel_id: "telegram".into(),
        account_id: "test".into(),
        chat_id: "-10042".into(),
        thread_id: Some("83".into()),
    }
}

fn channel(dir: &tempfile::TempDir) -> TelegramChannel {
    let store = ImStateStore::open(dir.path().join("state.json")).unwrap();
    TelegramChannel::new(Arc::new(store)).unwrap()
}

fn attachment(dir: &tempfile::TempDir, filename: &str, bytes: &[u8]) -> Attachment {
    let path = dir.path().join(filename);
    std::fs::write(&path, bytes).unwrap();
    Attachment {
        kind: AttachmentKind::from_path(&path),
        path,
        filename: filename.into(),
        mime_type: None,
        transcript: None,
    }
}

async fn serve(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/botfixture/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

#[tokio::test]
async fn text_and_uploads_keep_the_topic_buttons_and_single_caption() {
    let dir = tempfile::tempdir().unwrap();
    let ch = channel(&dir);
    assert!(ch.capabilities().supports_media_send);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let app = Router::new().fallback(post(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        let tx = tx.clone();
        async move {
            tx.send((uri, headers, body)).unwrap();
            Json(json!({"ok":true,"result":{"message_id":981}}))
        }
    }));
    let base = serve(app).await;
    let mut message = OutboundMessage::text("进度");
    message.buttons.push(ActionButton {
        label: "OK".into(),
        callback_data: "ok".into(),
        primary: false,
        danger: false,
    });
    outbound::send(&ch.client, &base, &target(), message.clone())
        .await
        .unwrap();
    let (uri, _, body) = rx.recv().await.unwrap();
    assert_eq!(uri.path(), "/botfixture/sendMessage");
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["chat_id"], "-10042");
    assert_eq!(body["message_thread_id"], 83);
    assert_eq!(body["text"], "进度");
    assert_eq!(
        body["reply_markup"]["inline_keyboard"][0][0]["callback_data"],
        "ok"
    );

    // OpusHead and a final page with a granule of 48,000 and no pre-skip.
    let mut opus = b"OggS\0\x02".to_vec();
    opus.resize(26, 0);
    opus.extend_from_slice(b"\x01\x13OpusHead");
    opus.resize(47, 0);
    opus.extend_from_slice(b"OggS\0\x04");
    opus.extend_from_slice(&48_000_u64.to_le_bytes());
    opus.resize(47 + 26, 0);
    opus.extend_from_slice(&[1, 1, 0]);
    for (name, method, field, mime) in [
        ("image.PNG", "sendPhoto", "photo", "image/png"),
        ("a.jpeg", "sendPhoto", "photo", "image/jpeg"),
        ("a.gif", "sendAnimation", "animation", "image/gif"),
        ("a.mp4", "sendVideo", "video", "video/mp4"),
        ("a.mp3", "sendAudio", "audio", "audio/mpeg"),
        ("a.m4a", "sendAudio", "audio", "audio/mp4"),
        ("a.opus", "sendVoice", "voice", "audio/ogg"),
        ("a.ogg", "sendVoice", "voice", "audio/ogg"),
        (
            "not-opus.ogg",
            "sendDocument",
            "document",
            "application/octet-stream",
        ),
        (
            "报告.zip",
            "sendDocument",
            "document",
            "application/octet-stream",
        ),
    ] {
        let data = if field == "voice" {
            opus.as_slice()
        } else {
            b"data\0\xff"
        };
        message.attachments = vec![attachment(&dir, name, data)];
        let receipt = outbound::send(&ch.client, &base, &target(), message.clone())
            .await
            .unwrap();
        assert_eq!(receipt.message_id, "981");
        let (uri, headers, bytes) = rx.recv().await.unwrap();
        assert_eq!(uri.path(), format!("/botfixture/{method}"));
        assert!(headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("multipart/form-data;"));
        assert_eq!(headers["content-length"], bytes.len().to_string());
        assert!(bytes.windows(data.len()).any(|w| w == data));
        let form = String::from_utf8_lossy(&bytes);
        let filename = if field == "voice" { "a.ogg" } else { name };
        assert!(form.contains(&format!("name=\"{field}\"; filename=\"{filename}\"")));
        assert!(form.contains(mime));
        assert!(form.contains("name=\"chat_id\"\r\n\r\n-10042\r\n"));
        assert!(form.contains("name=\"message_thread_id\"\r\n\r\n83\r\n"));
        assert!(form.contains("name=\"caption\"\r\n\r\n进度\r\n"));
        assert!(form.contains(&body["reply_markup"].to_string()));
        if field == "voice" {
            assert!(form.contains("name=\"duration\"\r\n\r\n1\r\n"));
        }
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn private_document_omits_unused_fields_and_accepts_1024_unicode_characters() {
    let dir = tempfile::tempdir().unwrap();
    let ch = channel(&dir);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let app = Router::new().route(
        "/botfixture/sendDocument",
        post(move |body: Bytes| {
            let tx = tx.clone();
            async move {
                tx.send(String::from_utf8(body.to_vec()).unwrap()).unwrap();
                Json(json!({"ok":true,"result":{"message_id":12}}))
            }
        }),
    );
    let base = serve(app).await;
    let dm = ChatTarget {
        chat_id: "12345".into(),
        thread_id: None,
        ..target()
    };
    let file = attachment(&dir, "test.txt", b"body");
    for caption in [None, Some("图".repeat(1024))] {
        let msg = OutboundMessage::attachment(file.clone(), caption.clone());
        outbound::send(&ch.client, &base, &dm, msg).await.unwrap();
        let form = rx.recv().await.unwrap();
        assert!(form.contains("name=\"chat_id\"\r\n\r\n12345\r\n"));
        assert!(!form.contains("message_thread_id") && !form.contains("reply_markup"));
        match caption {
            Some(s) => assert!(form.contains(&format!("name=\"caption\"\r\n\r\n{s}\r\n"))),
            None => assert!(!form.contains("name=\"caption\"")),
        }
    }
}

#[tokio::test]
async fn invalid_uploads_never_send_a_caption_or_switch_topics() {
    let dir = tempfile::tempdir().unwrap();
    let ch = channel(&dir);
    let file = attachment(&dir, "photo.jpg", &[]);
    let msg = OutboundMessage::attachment(file.clone(), Some("caption".into()));
    let handle = std::fs::File::create(&file.path).unwrap();
    for len in [0, outbound::MAX_FILE_BYTES + 1] {
        handle.set_len(len).unwrap();
        let err = outbound::send(&ch.client, "", &target(), msg.clone())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("50 MiB"));
    }
    handle.set_len(1).unwrap();
    let mut two = msg.clone();
    two.attachments.push(file);
    let mut long = msg.clone();
    long.text = "字".repeat(1025);
    let mut bad_name = msg.clone();
    bad_name.attachments[0].filename = "bad\r\nname".into();
    for invalid in [two, long, bad_name] {
        assert!(matches!(
            outbound::send(&ch.client, "", &target(), invalid).await,
            Err(ImError::Protocol(_))
        ));
    }
    let mut invalid = target();
    invalid.thread_id = Some("0".into());
    let err = outbound::send(&ch.client, "", &invalid, msg)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("thread_id"));
}

#[tokio::test]
async fn failures_never_return_token_urls_raw_errors_or_invented_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let ch = channel(&dir);
    let app = Router::new()
        .route("/botfixture/sendMessage", post(|| async {
            Json(json!({"ok":false,"error_code":429,"description":"private botfixture", "parameters":{"retry_after":7}}))
        }))
        .route("/botfixture/sendPhoto", post(|| async { "invalid botfixture" }))
        .route("/botfixture/sendDocument", post(|| async { Json(json!({"ok":true,"result":{}})) }))
        .route("/botfixture/sendVideo", post(|| async {
            (StatusCode::FORBIDDEN, Json(json!({"ok":true,"result":{"message_id":1}})))
        }))
        .route("/botfixture/sendAudio", post(|| async { Redirect::temporary("/unexpected") }))
        .route("/unexpected", post(|| async { Json(json!({"ok":true,"result":{"message_id":1}})) }));
    let base = serve(app).await;
    for (filename, expected) in [
        ("", "retry after 7s"),
        ("a.png", "invalid JSON"),
        ("a.zip", "missing message_id"),
        ("a.mp4", "403"),
        ("a.mp3", "307"),
    ] {
        let msg = if filename.is_empty() {
            OutboundMessage::text("hello")
        } else {
            OutboundMessage::attachment(attachment(&dir, filename, b"fixture"), None)
        };
        let err = outbound::send(&ch.client, &base, &target(), msg)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains(expected), "{err}");
        assert!(!err.contains("botfixture") && !err.contains("private"));
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/botfixture/", listener.local_addr().unwrap());
    let close = tokio::spawn(async move {
        for _ in 0..2 {
            drop(listener.accept().await.unwrap());
        }
    });
    let file = attachment(&dir, "report.txt", b"fixture");
    for msg in [
        OutboundMessage::text("hello"),
        OutboundMessage::attachment(file, None),
    ] {
        let err = outbound::send(&ch.client, &base, &target(), msg)
            .await
            .unwrap_err();
        assert!(matches!(err, ImError::Transport(_)));
        assert!(!format!("{err:?}").contains("botfixture"));
        assert!(!err.to_string().contains("http://"));
    }
    close.await.unwrap();
}
