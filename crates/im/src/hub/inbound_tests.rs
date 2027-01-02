use super::*;
use crate::agent_port::{
    CallContext, CallRequest, CallSession, ModelCatalog, ModelSelection, QuestionAnswer, SessionSummary, WorkspaceInfo,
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
struct Capture(
    Mutex<Vec<PromptInput>>,
    Mutex<Vec<PermissionDecision>>,
    Option<PathBuf>,
    Mutex<Vec<CallRequest>>,
);

mod calls;

#[async_trait]
impl AgentPort for Capture {
    async fn call_directory(&self, _: &str) -> ImResult<PathBuf> {
        self.2.clone().ok_or(ImError::Unsupported)
    }
    async fn call_context(&self, session: &str, _: Option<&Path>) -> ImResult<CallContext> {
        Ok(CallContext {
            session: CallSession {
                session_id: session.into(),
                ..Default::default()
            },
            project: "/project".into(),
            shared_project: None,
            web_search: true,
        })
    }
    async fn call_turn(
        &self,
        _: &CallSession,
        request: CallRequest,
    ) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
        let mut requests = self.3.lock().await;
        requests.push(request);
        let text = format!("Answer {}. It is **forty** dollars.", requests.len());
        Ok(Box::pin(stream::iter([
            AgentTurnEvent::TextDelta(text),
            AgentTurnEvent::TurnCompleted {
                full_text: String::new(),
                stop_reason: None,
            },
        ])))
    }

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
    async fn respond_permission(
        &self,
        _: &str,
        _: &str,
        decision: PermissionDecision,
    ) -> ImResult<()> {
        self.1.lock().await.push(decision);
        Ok(())
    }
    async fn respond_question(&self, _: &str, _: &str, _: QuestionAnswer) -> ImResult<()> {
        unreachable!()
    }
}

#[tokio::test]
async fn a_large_file_is_announced_and_then_confirmed_once() {
    use crate::channels::discord::DiscordChannel;
    const SIZE: usize = 21 * 1024 * 1024;
    let sent = Arc::new(Mutex::new(Vec::<String>::new()));
    let posts = sent.clone();
    let app = Router::new()
        .route("/attachments/22/1/{name}", get(|| async { vec![7u8; SIZE] }))
        .route(
            "/channels/22/messages",
            post(move |Json(body): Json<Value>| async move {
                posts.lock().await.push(body["content"].as_str().unwrap_or_default().into());
                Json(json!({"id":"55","channel_id":"22"}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
    state
        .save_account(AccountRecord {
            channel_id: "discord".into(),
            account_id: "11".into(),
            display_name: None,
            updated_at: Utc::now(),
            data: json!({"bot_token":"fixture"}),
        })
        .await
        .unwrap();
    state
        .update(|s| s.settings.allowed_senders.insert("discord".into(), vec!["88".into()]))
        .await
        .unwrap();
    let mut inbox = Inbox::new(dir.path().join("im"));
    inbox.mock_origin = Some(base.parse().unwrap());
    let agent = Arc::new(Capture::default());
    let hub = ImHub::with_inbox(agent.clone(), state.clone(), inbox);
    hub.register_channel(Arc::new(DiscordChannel::local(state, &base))).await;
    let data = json!({"type":0,"id":"41","author":{"id":"88"},"channel_id":"22","guild_id":"1",
    "content":"<@!11> summarise","mentions":[{"id":"11"}],"attachments":[
        {"filename":"lesson.mp3","url":"https://cdn.discordapp.com/attachments/22/1/lesson.mp3","size":SIZE}
    ]});
    hub.clone().handle_event(DiscordChannel::message("11", &data).unwrap()).await;

    let prompts = agent.0.lock().await;
    let folder = dir.path().join("im/test/attachments").canonicalize().unwrap();
    assert_eq!(prompts[0].attachments[0].path.parent(), Some(folder.as_path()));
    let sent = sent.lock().await;
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(sent[0].contains("lesson.mp3") && sent[0].contains("21 MiB"), "{sent:?}");
    assert!(sent[1].contains("文件接收完成"), "{sent:?}");
    assert!(sent[2].contains("answer"), "{sent:?}");
}

#[tokio::test]
async fn discord_gates_files_and_buttons_by_sender_and_conversation() {
    use crate::channels::discord::DiscordChannel;
    let hits = Arc::new(AtomicUsize::new(0));
    let downloads = hits.clone();
    let app = Router::new()
        .route(
            "/attachments/22/{id}/{name}",
            get(move |headers: axum::http::HeaderMap| async move {
                assert!(!headers.contains_key("authorization"));
                downloads.fetch_add(1, Ordering::SeqCst);
                "bytes"
            }),
        )
        .route(
            "/channels/22/messages",
            post(|| async { Json(json!({"id":"55","channel_id":"22"})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
    state
        .save_account(AccountRecord {
            channel_id: "discord".into(),
            account_id: "11".into(),
            display_name: None,
            updated_at: Utc::now(),
            data: json!({"bot_token":"fixture"}),
        })
        .await
        .unwrap();
    state
        .update(|s| {
            s.settings
                .allowed_senders
                .insert("discord".into(), vec!["88".into()])
        })
        .await
        .unwrap();
    let mut inbox = Inbox::new(dir.path().join("im"));
    inbox.mock_origin = Some(base.parse().unwrap());
    let agent = Arc::new(Capture::default());
    let hub = ImHub::with_inbox(agent.clone(), state.clone(), inbox);
    hub.register_channel(Arc::new(DiscordChannel::local(state, &base)))
        .await;
    let mut data = json!({"type":0,"id":"40","author":{"id":"77"},"channel_id":"22","guild_id":"1",
    "content":"<@!11> /help","mentions":[{"id":"11"}],"attachments":[
        {"filename":"../pic.png","url":"https://cdn.discordapp.com/attachments/22/1/pic.png?sig=private","size":5},
        {"filename":"doc.txt","url":"https://cdn.discordapp.com/attachments/22/2/doc.txt"},
        {"filename":"bad","url":"https://other.invalid/attachments/22/3/bad"}
    ]});
    hub.clone()
        .handle_event(DiscordChannel::message("11", &data).unwrap())
        .await;
    data["author"]["id"] = json!("88");
    data["content"] = json!("<@111> /help");
    assert!(DiscordChannel::message("11", &data).is_none());
    data["content"] = json!("<@11> /help");
    data["author"]["bot"] = json!(true);
    assert!(DiscordChannel::message("11", &data).is_none());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    data["author"]["bot"] = json!(false);
    data["id"] = json!("41");
    for _ in 0..2 {
        hub.clone()
            .handle_event(DiscordChannel::message("11", &data).unwrap())
            .await;
    }
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let inputs = agent.0.lock().await;
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].text, "/help");
    assert_eq!(inputs[0].attachments.len(), 2);
    assert_eq!(inputs[0].attachments[0].kind, AttachmentKind::Image);
    assert_eq!(inputs[0].attachments[0].filename, "pic.png");
    assert_eq!(inputs[0].attachments[1].kind, AttachmentKind::File);
    drop(inputs);
    let target = ChatTarget {
        channel_id: "discord".into(),
        account_id: "11".into(),
        chat_id: "22".into(),
        thread_id: None,
    };
    hub.interactions
        .register_approval(
            target.conversation_key(),
            "test".into(),
            "req".into(),
            "tool".into(),
            "Bash".into(),
            json!({}),
        )
        .await;
    for (sender, chat, expected) in [
        ("77", "22", 0),
        ("88", "23", 0),
        ("88", "22", 1),
        ("88", "22", 1),
    ] {
        hub.handle_card_action(CardActionEvent {
            action_id: "99".into(),
            target: ChatTarget {
                chat_id: chat.into(),
                ..target.clone()
            },
            sender_id: sender.into(),
            callback_data: "approve|req|allow".into(),
            message_id: Some("55".into()),
        })
        .await
        .unwrap();
        assert_eq!(agent.1.lock().await.len(), expected);
    }
    assert_eq!(agent.1.lock().await[0], PermissionDecision::AllowOnce);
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
    let mut inbox = Inbox::new(dir.path().join("im"));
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
    assert!(!dir.path().join("im").exists());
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
