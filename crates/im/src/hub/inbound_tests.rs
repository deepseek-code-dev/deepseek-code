use super::*;
use crate::agent_port::{
    ModelCatalog, ModelSelection, QuestionAnswer, SessionSummary, WorkspaceInfo,
};
use crate::channels::slack::{parse_envelope, SlackChannel};
use crate::state::AccountRecord;
use async_trait::async_trait;
use axum::{
    routing::{get, post},
    Json, Router,
};
use futures::stream::{self, BoxStream};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Capture(Mutex<Vec<PromptInput>>);

#[async_trait]
impl AgentPort for Capture {
    async fn create_session(&self, _: Option<&str>, _: Option<&Path>) -> ImResult<SessionSummary> {
        Ok(SessionSummary {
            session_id: "test".into(),
            title: "test".into(),
            workspace_path: None,
            updated_at: Utc::now(),
            archived: false,
        })
    }
    async fn session_exists(&self, _: &str) -> ImResult<bool> {
        Ok(true)
    }
    async fn prompt(
        &self,
        _: &str,
        input: PromptInput,
    ) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
        self.0.lock().await.push(input);
        Ok(Box::pin(stream::iter([AgentTurnEvent::TurnCompleted {
            full_text: "answer".into(),
            stop_reason: None,
        }])))
    }
    async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> {
        Ok(vec![])
    }
    async fn list_sessions(&self, _: Option<&Path>) -> ImResult<Vec<SessionSummary>> {
        Ok(vec![])
    }
    async fn list_models(&self, _: Option<&str>) -> ImResult<ModelCatalog> {
        unreachable!()
    }
    async fn select_model(&self, _: &str, _: ModelSelection) -> ImResult<ModelSelection> {
        unreachable!()
    }
    async fn cancel(&self, _: &str) -> ImResult<()> {
        unreachable!()
    }
    async fn compact(&self, _: &str) -> ImResult<String> {
        unreachable!()
    }
    async fn respond_permission(&self, _: &str, _: &str, _: PermissionDecision) -> ImResult<()> {
        unreachable!()
    }
    async fn respond_question(&self, _: &str, _: &str, _: QuestionAnswer) -> ImResult<()> {
        unreachable!()
    }
}

#[tokio::test]
async fn gate_precedes_metadata_and_download_and_failed_captions_are_not_commands() {
    let hits = Arc::new(AtomicUsize::new(0));
    let calls = hits.clone();
    let downloads = hits.clone();
    let replies = Arc::new(Mutex::new(Vec::new()));
    let sent = replies.clone();
    let app = Router::new()
        .route(
            "/api/files.info",
            get(move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Json(json!({"ok":false,"error":"missing_scope"}))
            }),
        )
        .route(
            "/files-pri/F2",
            get(move || async move {
                downloads.fetch_add(1, Ordering::SeqCst);
                "downloaded"
            }),
        )
        .route(
            "/chat.postMessage",
            post(move |Json(body): Json<Value>| async move {
                sent.lock().await.push(body);
                Json(json!({"ok":true,"ts":"10.1"}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
    state
        .save_account(AccountRecord {
            channel_id: "slack".into(),
            account_id: "B".into(),
            display_name: None,
            updated_at: Utc::now(),
            data: json!({"account_id":"B","bot_token":"fixture-only","app_token":"app-only"}),
        })
        .await
        .unwrap();
    state
        .update(|s| {
            s.settings
                .allowed_senders
                .insert("slack".into(), vec!["U".into()])
        })
        .await
        .unwrap();
    let mut inbox = Inbox::new(dir.path().into());
    inbox.mock_origin = Some(base.parse().unwrap());
    let agent = Arc::new(Capture::default());
    let hub = ImHub::with_inbox(agent.clone(), state.clone(), inbox);
    hub.register_channel(Arc::new(SlackChannel::with_api_base(state, base).unwrap()))
        .await;
    let event = |id: &str, user: &str, text: &str, mentioned: bool, valid: bool| {
        let mut files = vec![json!({"id":"F1"})];
        if valid {
            files.push(json!({"id":"F2","name":"report.txt","url_private":"https://files.slack.com/files-pri/F2"}));
        }
        let mut event = parse_envelope(&json!({"type":"events_api","payload":{"event_id":id,"event":{
            "type":"app_mention", "channel":"C", "ts":"1.1", "thread_ts":"1.0", "user":user, "files":files,"text":text
        }}}),"B").unwrap();
        let InboundEvent::Media(msg, _) = &mut event else {
            panic!()
        };
        msg.mentioned_bot = mentioned;
        event
    };
    hub.clone()
        .handle_event(event("1", "other", "ignored", true, true))
        .await;
    hub.clone()
        .handle_event(event("2", "U", "ignored", false, true))
        .await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert!(replies.lock().await.is_empty());
    assert!(!dir.path().join("im-inbound").exists());
    hub.clone()
        .handle_event(event("3", "U", "", true, false))
        .await;
    assert!(agent.0.lock().await.is_empty());
    for _ in 0..2 {
        hub.clone()
            .handle_event(event("4", "U", "/help", true, false))
            .await;
    }
    hub.clone()
        .handle_event(event("5", "U", "read", true, true))
        .await;
    assert_eq!(hits.load(Ordering::SeqCst), 4);
    let inputs = agent.0.lock().await;
    assert_eq!(inputs.len(), 2);
    assert!(inputs[0].attachments.is_empty());
    assert_eq!(inputs[0].text, "/help");
    assert_eq!(inputs[1].text, "read");
    assert_eq!(inputs[1].attachments.len(), 1);
    assert_eq!(
        std::fs::read(&inputs[1].attachments[0].path).unwrap(),
        b"downloaded"
    );
    let sent = replies.lock().await;
    assert_eq!(
        sent.iter()
            .filter(|body| body.to_string().contains("files:read"))
            .count(),
        3
    );
    assert!(sent
        .iter()
        .all(|body| body["thread_ts"] == "1.0" && body["channel"] == "C"));
}
