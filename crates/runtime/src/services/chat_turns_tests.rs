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
