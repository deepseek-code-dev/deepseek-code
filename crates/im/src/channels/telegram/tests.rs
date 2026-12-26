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
    let mut message = OutboundMessage::text("**进度**");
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
        body["entities"],
        json!([{"type":"bold","offset":0,"length":2}])
    );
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
        assert!(form.contains(&format!(
            "name=\"caption_entities\"\r\n\r\n{}\r\n",
            body["entities"]
        )));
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

#[test]
fn markdown_styles_and_literals_use_visible_utf16_ranges() {
    let input = "# 标题\n😀 **粗** *斜* ~~删~~ `a<b` [链接](https://example.org/a?b&c)\n\n> 引用\n\n- 一\n- 二\n\n3. 三\n\n|A|B|\n|---|---|\n|1|2|";
    let parts = markdown::render(input, 4096);
    let part = &parts[0];
    assert_eq!(
        part.text,
        "标题\n😀 粗 斜 删 a<b 链接\n\n引用\n\n• 一\n• 二\n\n3. 三\n\nA | B\n1 | 2"
    );
    let units: Vec<_> = part.text.encode_utf16().collect();
    let entities = part.telegram_entities.as_ref().unwrap();
    assert_eq!(entities[5]["url"], "https://example.org/a?b&c");
    let ranges: Vec<_> = entities
        .iter()
        .map(|e| {
            let start = e["offset"].as_u64().unwrap() as usize;
            let end = start + e["length"].as_u64().unwrap() as usize;
            (
                e["type"].as_str().unwrap(),
                String::from_utf16(&units[start..end]).unwrap(),
            )
        })
        .collect();
    assert_eq!(
        ranges,
        [
            ("bold", "标题"),
            ("bold", "粗"),
            ("italic", "斜"),
            ("strikethrough", "删"),
            ("code", "a<b"),
            ("text_link", "链接"),
            ("blockquote", "引用"),
            ("pre", "A | B\n1 | 2")
        ]
        .map(|(kind, text)| (kind, text.to_string()))
    );
    for text in [
        "a_b < x & y > 2 * 3 <b>literal</b>",
        "*",
        "_",
        "<",
        ">",
        "&",
        "**pending",
        "```rust",
    ] {
        assert_eq!(markdown::render(text, 4096)[0].text, text);
    }
    let nested = markdown::render("**a`b`c**", 4096);
    assert_eq!(
        nested[0].telegram_entities.as_ref().unwrap(),
        &vec![
            json!({"type":"bold","offset":0,"length":1}),
            json!({"type":"code","offset":1,"length":1}),
            json!({"type":"bold","offset":2,"length":1})
        ]
    );
}

#[test]
fn stream_parts_keep_fitting_blocks_and_reopen_oversized_pre() {
    let dir = tempfile::tempdir().unwrap();
    let ch = channel(&dir);
    let parts = ch
        .format_stream_reply("abcd\n```rust\n123\n456\n```", 7)
        .unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[1].text, "123\n456");
    let code = "😀".repeat(2049);
    let parts = ch
        .format_stream_reply(&format!("```rust\n{code}"), 4096)
        .unwrap();
    assert_eq!(parts.len(), 2);
    for (part, length) in parts.iter().zip([4096, 2]) {
        assert_eq!(part.text.encode_utf16().count(), length);
        assert_eq!(
            part.telegram_entities.as_ref().unwrap(),
            &vec![json!({"type":"pre","language":"rust","offset":0,"length":length})]
        );
    }
    assert_eq!(parts[0].text.clone() + &parts[1].text, code);
}

#[tokio::test]
async fn parse_rejection_retries_only_the_same_send_edit_or_upload_as_plain_text() {
    let dir = tempfile::tempdir().unwrap();
    let ch = channel(&dir);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let app = Router::new().fallback(post(move |uri: Uri, body: Bytes| {
        let tx = tx.clone();
        async move {
            let body = String::from_utf8(body.to_vec()).unwrap();
            let reject = body.contains("entities");
            tx.send((uri, body)).unwrap();
            if reject {
                let error = json!({"ok":false,"error_code":400,"description":"Bad Request: can't parse entities: bad offset"});
                (StatusCode::BAD_REQUEST, Json(error))
            } else {
                (StatusCode::OK, Json(json!({"ok":true,"result":{"message_id":42}})))
            }
        }
    }));
    let base = serve(app).await;
    let text = "😀".repeat(512);
    let file = attachment(&dir, "test.txt", b"payload");
    for method in ["sendMessage", "editMessageText", "sendDocument"] {
        match method {
            "sendMessage" => {
                let mut msg = OutboundMessage::text("**ok**");
                msg.buttons.push(ActionButton {
                    label: "OK".into(),
                    callback_data: "approve".into(),
                    primary: true,
                    danger: false,
                });
                outbound::send(&ch.client, &base, &target(), msg)
                    .await
                    .unwrap();
            }
            "editMessageText" => outbound::edit(
                &ch.client,
                &base,
                &target(),
                42,
                OutboundMessage::text("```rust\na < b && c"),
            )
            .await
            .unwrap(),
            _ => {
                let msg = OutboundMessage::attachment(file.clone(), Some(format!("**{text}**")));
                outbound::send(&ch.client, &base, &target(), msg)
                    .await
                    .unwrap();
            }
        }
        for formatted in [true, false] {
            let (uri, body) = rx.try_recv().unwrap();
            assert_eq!(uri.path(), format!("/botfixture/{method}"));
            assert_eq!(body.contains("entities"), formatted);
            if method == "sendDocument" {
                assert!(body.contains("payload") && body.contains(&text));
                assert_eq!(body.contains("caption_entities"), formatted);
            } else {
                let json: Value = serde_json::from_str(&body).unwrap();
                if method == "sendMessage" {
                    assert_eq!(json["text"], "ok");
                    assert_eq!(json["message_thread_id"], 83);
                    assert_eq!(
                        json["reply_markup"]["inline_keyboard"][0][0]["callback_data"],
                        "approve"
                    );
                } else {
                    assert_eq!(json["text"], "a < b && c");
                    assert_eq!(json["message_id"], 42);
                    if formatted {
                        assert_eq!(json["entities"][0]["language"], "rust");
                    }
                }
            }
        }
    }
    let long = OutboundMessage::attachment(file, Some(format!("{text}a")));
    assert!(outbound::send(&ch.client, &base, &target(), long)
        .await
        .is_err());
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn notification_splits_after_rendering_and_unchanged_edit_never_resends() {
    let dir = tempfile::tempdir().unwrap();
    let ch = channel(&dir);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let app = Router::new().fallback(post(move |uri: Uri, Json(body): Json<Value>| {
        let tx = tx.clone();
        async move {
            let edit = uri.path().ends_with("editMessageText");
            tx.send(body).unwrap();
            if edit {
                let error = json!({"ok":false,"error_code":400,"description":"Bad Request: message is not modified"});
                (StatusCode::BAD_REQUEST, Json(error))
            } else {
                (StatusCode::OK, Json(json!({"ok":true,"result":{"message_id":42}})))
            }
        }
    }));
    let base = serve(app).await;
    let text = "😀".repeat(2048);
    let msg = OutboundMessage {
        proactive: true,
        ..OutboundMessage::text(format!("**{text}x**"))
    };
    outbound::send(&ch.client, &base, &target(), msg)
        .await
        .unwrap();
    for (expected, length) in [(text.as_str(), 4096), ("x", 1)] {
        let body = rx.try_recv().unwrap();
        assert_eq!(body["text"], expected);
        assert_eq!(
            body["entities"],
            json!([{"type":"bold","offset":0,"length":length}])
        );
    }
    let part = markdown::render("`**literal**`", 4096).pop().unwrap();
    outbound::edit(&ch.client, &base, &target(), 42, part)
        .await
        .unwrap();
    let edit = rx.try_recv().unwrap();
    assert_eq!(edit["text"], "**literal**");
    assert_eq!(edit["entities"][0]["type"], "code");
    assert!(rx.try_recv().is_err());
}
