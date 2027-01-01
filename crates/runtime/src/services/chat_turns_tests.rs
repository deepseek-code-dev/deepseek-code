use super::*;
use crate::runtime::{RuntimePaths, SessionStore};
use futures::StreamExt;
use serde_json::json;

fn session() -> (tempfile::TempDir, Arc<Stores>, String) {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let db = paths.open_database().unwrap();
    let id = SessionStore::new(db.clone())
        .create(root.path(), "fixture", "fixture")
        .unwrap();
    (root, db, id)
}

fn result(db: &Arc<Stores>, id: &str, text: &str) {
    db.open_session(id)
        .unwrap()
        .enqueue_cli_input(QueueOrigin::TaskNotification, text)
        .unwrap();
}

#[tokio::test]
async fn im_attachments_survive_history_and_only_inbox_media_are_embedded() {
    use crate::runtime::{with_account_scope, AccountScope};
    use deepseek_code_im::channel::Attachment;
    let (_root, db, id) = session();
    let data = db.data_dir().canonicalize().unwrap();
    let inbox = data.join("data/im").join(&id).join("attachments");
    std::fs::create_dir_all(&inbox).unwrap();
    let media = |kind, filename: &str, bytes: &[u8]| {
        let path = inbox.join(filename);
        std::fs::write(&path, bytes).unwrap();
        Attachment {
            kind,
            path,
            filename: filename.into(),
            mime_type: None,
            transcript: None,
        }
    };
    let input = PromptInput {
        text: "caption".into(),
        mode: PromptMode::Queue,
        workspace_path: None,
        quote_text: Some("quoted".into()),
        origin: None,
        attachments: vec![
            media(
                AttachmentKind::Image,
                "first.jpg",
                b"\x89PNG\r\n\x1a\nfixture",
            ),
            media(AttachmentKind::Image, "second.png", b"GIF89afixture"),
            media(AttachmentKind::Audio, "clip.ogg", b"OggSfixture"),
            media(AttachmentKind::Video, "movie.mp4", b"movie"),
            media(AttachmentKind::File, "data.txt", b"doc"),
            media(AttachmentKind::Image, "broken.png", b"not an image"),
            media(AttachmentKind::Image, "../outside.png", b"GIF89aprivate"),
        ],
    };
    with_account_scope(AccountScope { data_dir: data, confined: false }, async {
        let turn = admit_input(&db, &id, &input, ApiFormat::OpenAI).await.unwrap().unwrap();
        let saved = serde_json::to_string(&turn.messages).unwrap();
        for expected in ["caption", "quoted", "movie.mp4", "data.txt", "broken.png"] {
            assert!(saved.contains(expected), "{expected}: {saved}");
        }
        for mime in ["image/png", "image/gif"] {
            assert_eq!(saved.matches(&format!("data:{mime};base64,")).count(), 1, "{saved}");
        }
        let block = turn.messages[0]["content"].as_array().unwrap().iter()
            .find(|b| b["type"] == "attachment").unwrap();
        assert_eq!(block["source"]["type"], "media_ref");
        assert_eq!(block["source"]["media_type"], "audio/ogg");
        let marker = crate::runtime::attachment_text(block).unwrap();
        let body = json!({"messages":[{"role":"user", "content":marker}]});
        let model = serde_json::from_value(json!({"id":"fixture", "name":"fixture", "enabled":true, "supports_web_search":false, "input":["text"]})).unwrap();
        let (tx, rx) = mpsc::channel(8);
        let projected = crate::media::scope(tx.clone(), Some(db.clone()),
            crate::media::expand(body, &model, "openai-completions")).await.to_string();
        assert!(projected.contains("voice-config") && !projected.contains("input_audio"), "{projected}");
        tx.send(EngineEvent::MessageStop { full_text:"answer".into(), stop_reason:None }).await.unwrap();
        let mut stream = stream(db.clone(), id.clone(), turn, rx, Default::default(), false);
        assert!(matches!(stream.next().await, Some(AgentTurnEvent::TurnCompleted { full_text, .. })
            if full_text.contains("answer") && full_text.contains("voice-config")));
        drop(stream);
        std::fs::remove_file(&input.attachments[0].path).unwrap();
        let (messages, _) = db.open_session(&id).unwrap().read(|r| r.model_history(&ApiFormat::Anthropic)).unwrap();
        let replay = serde_json::to_string(&messages).unwrap();
        assert!(replay.contains("image/png") && replay.contains("image/gif") && replay.contains("caption"), "{replay}");
    }).await;
}

#[tokio::test]
async fn a_background_result_waits_until_the_chat_runs_it() {
    let (_root, db, id) = session();
    let format = ApiFormat::OpenAI;
    assert!(admit(&db, &id, None, &format).unwrap().is_none());
    assert_eq!(collect_background(&db, &id).unwrap(), BackgroundWork::default());

    result(&db, &id, "<task-notification>build finished</task-notification>");
    assert!(collect_background(&db, &id).unwrap().waiting);
    let turn = admit(&db, &id, None, &format).unwrap().expect("a waiting result");
    assert!(json!(turn.messages).to_string().contains("build finished"));
    assert!(admit(&db, &id, Some("hello"), &format).is_err(), "the turn owns the session");
    drop(turn);
    assert!(!collect_background(&db, &id).unwrap().waiting);

    // What the user queued elsewhere is not the chat's to start.
    db.open_session(&id).unwrap().enqueue_cli_input(QueueOrigin::User, "mine").unwrap();
    assert!(!collect_background(&db, &id).unwrap().waiting);
    assert!(admit(&db, &id, None, &format).unwrap().is_none());
}

#[tokio::test]
async fn a_turn_keeps_tool_times_and_the_reply_of_every_segment() {
    let (_root, db, id) = session();
    let turn = admit(&db, &id, Some("run it"), &ApiFormat::OpenAI).unwrap().unwrap();
    let first = turn.assistant_id.clone();
    let (send, events) = mpsc::channel(32);
    let mut stream = stream(db.clone(), id.clone(), turn, events, Default::default(), false);
    let history = ExecutorHistory::Session(db.open_session(&id).unwrap());
    let feed = async {
        send.send(EngineEvent::Text("before".into())).await.unwrap();
        send.send(EngineEvent::ToolUseStart {
            tool_use_id: "call".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command":"true"}),
            text_before: String::new(),
            display_title: None,
        }).await.unwrap();
        send.send(EngineEvent::ToolBodyDuration {
            tool_use_id: "call".into(),
            started_at_ms: 1_700_000_000_000,
            duration_ms: 1234,
        }).await.unwrap();
        send.send(EngineEvent::ToolUseDone {
            tool_use_id: "call".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command":"true"}),
            output: "ok".into(),
            is_error: false,
        }).await.unwrap();
        let next = history.rollover_segment_after_input(&first).unwrap();
        send.send(EngineEvent::SegmentRollover { session_id: id.clone(), assistant_id: Some(next) }).await.unwrap();
        send.send(EngineEvent::MessageStop { full_text: "after".into(), stop_reason: Some("end_turn".into()) }).await.unwrap();
    };
    let read = async {
        let mut reply = None;
        while let Some(event) = stream.next().await {
            if let AgentTurnEvent::TurnCompleted { full_text, .. } = event {
                reply = Some(full_text);
            }
        }
        reply
    };
    let (_, reply) = tokio::join!(feed, read);
    assert_eq!(reply.as_deref(), Some("before\n\nafter"));

    assert_eq!(history.message_text(&first).unwrap().as_deref(), Some("before"));
    let (duration, output): (i64, String) = rusqlite::Connection::open(
        db.data_dir().join(format!("data/sessions/{id}/session.db")),
    )
    .unwrap()
    .query_row(
        "SELECT t.duration_ms, c.output FROM deepseek_code_tool_calls c JOIN deepseek_code_tool_call_timings t ON t.tool_call_id = c.id",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap();
    assert_eq!((duration, output.as_str()), (1234, "ok"));
}
