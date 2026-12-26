use super::*;
use serde_json::json;

fn account() -> TelegramAccount {
    TelegramAccount {
        account_id: "one".into(),
        bot_token: String::new(),
        bot_username: Some("@Our_Bot".into()),
    }
}

fn item(id: i64, caption: &str) -> Value {
    json!({
        "chat":{"id":-1,"type":"supergroup"},"from":{"id":7},"message_thread_id":4,
        "message_id":id,"media_group_id":"album","caption":caption,
        "photo":[{"file_id":id.to_string()}]
    })
}

fn file_id(file: &RemoteFile) -> &str {
    match &file.source {
        Source::Telegram(id) => id,
        #[allow(unreachable_patterns)]
        _ => panic!("expected telegram file"),
    }
}

#[test]
fn largest_photo_by_area_and_media_metadata() {
    use AttachmentKind::*;
    let photo = media(&json!({"photo":[
        {"file_id":"large","width":1200,"height":800,"file_size":42},
        {"file_id":"wide","width":1500,"height":100,"file_size":99}
    ]}))
    .unwrap();
    assert_eq!(file_id(&photo), "large");
    assert_eq!(photo.size, Some(42));
    assert_eq!(photo.mime.as_deref(), Some("image/jpeg"));
    assert_eq!(photo.kind, Image);
    for (key, kind) in [
        ("video", Video),
        ("video_note", Video),
        ("animation", Video),
        ("voice", Audio),
        ("audio", Audio),
        ("document", File),
    ] {
        let f = media(&json!({(key):{"file_id":"id"}})).unwrap();
        assert_eq!(f.kind, kind);
        assert!(!f.name.is_empty());
    }
    let animation =
        media(&json!({"animation":{"file_id":"anim"},"document":{"file_id":"doc"}})).unwrap();
    assert_eq!(file_id(&animation), "anim");
    for doc in [
        json!({"file_name":"img.PNG"}),
        json!({"mime_type":"image/webp"}),
    ] {
        assert_eq!(media(&json!({"document":doc})).unwrap().kind, Image);
    }
}

#[tokio::test]
async fn private_text_caption_and_missing_id() {
    let (tx, mut rx) = mpsc::channel(3);
    let (parts, _rx) = mpsc::channel(1);
    let mut m = json!({"chat":{"id":5,"type":"private"},"text":" hi "});
    dispatch(&account(), &m, &tx, &parts).await;
    let InboundEvent::Message(msg) = rx.try_recv().unwrap() else {
        panic!()
    };
    assert_eq!(msg.text, "hi");
    m["text"] = Value::Null;
    m["document"] = json!({"file_name":"paper.pdf", "mime_type":"application/pdf"});
    for caption in ["", "please read"] {
        m["caption"] = json!(caption);
        dispatch(&account(), &m, &tx, &parts).await;
        let InboundEvent::Media(msg, files) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(msg.text, caption);
        assert!(msg.attachments.is_empty());
        assert_eq!(files[0].name, "paper.pdf");
        assert_eq!(file_id(&files[0]), "");
    }
}

#[tokio::test]
async fn group_media_requires_our_exact_username_not_a_reply_or_a_command() {
    let unnamed = TelegramAccount {
        bot_username: None,
        ..account()
    };
    assert!(!addressed(&unnamed, "@our_bot"));
    for s in [
        "/hello",
        "/hello@other_bot",
        "@our_bot2",
        "@our_bot_x",
        "name@our_bot",
    ] {
        assert!(!addressed(&account(), s), "{s}");
    }
    for s in ["/hello@our_bot", "hello @OUR_BOT!", "@our_bot，请看"] {
        assert!(addressed(&account(), s), "{s}");
    }
    let (tx, mut events) = mpsc::channel(2);
    let (parts, _rx) = mpsc::channel(1);
    let mut m = item(1, "/help");
    m["media_group_id"] = Value::Null;
    m["reply_to_message"] = json!({"from":{"is_bot":true,"username":"our_bot"}});
    dispatch(&account(), &m, &tx, &parts).await;
    assert!(matches!(events.try_recv(), Ok(InboundEvent::Media(msg, _)) if !msg.mentioned_bot));
    m["photo"] = Value::Null;
    m["text"] = json!("/help");
    dispatch(&account(), &m, &tx, &parts).await;
    assert!(matches!(events.try_recv(), Ok(InboundEvent::Message(msg)) if msg.mentioned_bot));
}

#[tokio::test(start_paused = true)]
async fn separate_batches_merge_once_in_message_order_without_more_updates() {
    let (tx, mut events) = mpsc::channel(2);
    let (parts, rx) = mpsc::channel(8);
    let window = Duration::from_secs(10);
    let drain = collect_albums(rx, &tx, window);
    let tx = tx.clone();
    let send = async move {
        dispatch(&account(), &item(11, "second @our_bot"), &tx, &parts).await;
        tokio::time::sleep(Duration::from_secs(8)).await;
        assert!(events.try_recv().is_err());
        for _ in 0..2 {
            dispatch(&account(), &item(2, "first"), &tx, &parts).await;
        }
        let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
            .await
            .unwrap()
            .unwrap();
        let InboundEvent::Media(msg, files) = event else {
            panic!()
        };
        assert_eq!(msg.message_id, "2");
        assert_eq!(msg.text, "first\nsecond @our_bot");
        assert!(msg.mentioned_bot);
        assert_eq!(files.iter().map(file_id).collect::<Vec<_>>(), ["2", "11"]);
    };
    tokio::join!(drain, send);
}

#[tokio::test(start_paused = true)]
async fn album_scope_and_overflow_are_bounded() {
    let (tx, mut events) = mpsc::channel(8);
    let (parts, rx) = mpsc::channel(32);
    for id in 1..=MAX_FILES + 4 {
        let caption = if id == MAX_FILES + 4 { "@our_bot" } else { "" };
        dispatch(&account(), &item(id as i64, caption), &tx, &parts).await;
    }
    let mut other = account();
    other.account_id = "two".into();
    dispatch(&other, &item(1, ""), &tx, &parts).await;
    for key in [
        "/from/id",
        "/chat/id",
        "/message_thread_id",
        "/media_group_id",
    ] {
        let mut m = item(1, "/ignore");
        *m.pointer_mut(key).unwrap() = if key == "/media_group_id" {
            json!("other")
        } else {
            json!(99)
        };
        dispatch(&account(), &m, &tx, &parts).await;
    }
    drop(parts);
    collect_albums(rx, &tx, Duration::from_secs(1)).await;
    assert_eq!(events.len(), 6);
    for i in 0..6 {
        let InboundEvent::Media(msg, files) = events.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(msg.mentioned_bot, i == 0);
        assert_eq!(files.len(), if i == 0 { MAX_FILES + 1 } else { 1 });
    }
}
