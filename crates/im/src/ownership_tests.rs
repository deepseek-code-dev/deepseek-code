use super::*;
use crate::agent_port::*;
use crate::channel::*;
use crate::state::{AccountRecord, ImStateStore};
use async_trait::async_trait;
use futures::stream::BoxStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct NoAgent;
fn unused<T>() -> ImResult<T> {
    Err(ImError::Unsupported)
}

#[async_trait]
impl AgentPort for NoAgent {
    async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> { unused() }
    async fn list_sessions(&self, _: Option<&Path>) -> ImResult<Vec<SessionSummary>> { unused() }
    async fn create_session(&self, _: Option<&str>, _: Option<&Path>) -> ImResult<SessionSummary> { unused() }
    async fn session_exists(&self, _: &str) -> ImResult<bool> { unused() }
    async fn list_models(&self, _: Option<&str>) -> ImResult<ModelCatalog> { unused() }
    async fn select_model(&self, _: &str, _: ModelSelection) -> ImResult<ModelSelection> { unused() }
    async fn prompt(&self, _: &str, _: PromptInput) -> ImResult<BoxStream<'static, AgentTurnEvent>> { unused() }
    async fn cancel(&self, _: &str) -> ImResult<()> { unused() }
    async fn compact(&self, _: &str) -> ImResult<String> { unused() }
    async fn respond_permission(&self, _: &str, _: &str, _: PermissionDecision) -> ImResult<()> { unused() }
    async fn respond_question(&self, _: &str, _: &str, _: QuestionAnswer) -> ImResult<()> { unused() }
}

/// Stands for the platform: counts how often and whether it is connected.
#[derive(Default)]
struct Slack {
    starts: AtomicUsize,
    running: AtomicBool,
    /// Edits to refuse, and what happened.
    refuse: AtomicUsize,
    log: std::sync::Mutex<Vec<&'static str>>,
}

#[async_trait]
impl ImChannel for Slack {
    fn id(&self) -> &'static str { "slack" }
    fn display_name(&self) -> &'static str { "Slack" }
    fn capabilities(&self) -> ChannelCapabilities { Default::default() }
    async fn status(&self) -> ChannelStatus { unimplemented!() }
    async fn start(&self, _: mpsc::Sender<InboundEvent>, cancel: CancellationToken) -> ImResult<()> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.running.store(true, Ordering::SeqCst);
        cancel.cancelled().await;
        self.running.store(false, Ordering::SeqCst);
        Ok(())
    }
    async fn disconnect(&self) -> ImResult<()> { unused() }
    async fn send(&self, _: &ChatTarget, _: OutboundMessage) -> ImResult<DeliveryReceipt> {
        self.log.lock().unwrap().push("send");
        Ok(DeliveryReceipt { message_id: "new".into(), sent_at: chrono::Utc::now() })
    }
    async fn edit(&self, _: &ChatTarget, _: &DeliveryReceipt, _: OutboundMessage) -> ImResult<()> {
        self.log.lock().unwrap().push("edit");
        if self.refuse.load(Ordering::SeqCst) == 0 {
            return Ok(());
        }
        self.refuse.fetch_sub(1, Ordering::SeqCst);
        unused()
    }
}

struct Program {
    host: Host,
    channel: Arc<Slack>,
}

impl Program {
    async fn new(dir: &Path, name: &str) -> Self {
        let state = Arc::new(ImStateStore::open(dir.join("state.json")).unwrap());
        let hub = ImHub::new(Arc::new(NoAgent), state, dir.join("media"));
        let channel = Arc::new(Slack::default());
        hub.register_channel(channel.clone()).await;
        Self { host: Host::new(hub, dir.into(), name.into()), channel }
    }

    /// One round, then whether the channel runs here.
    async fn check(&self) -> bool {
        self.host.check().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.channel.running.load(Ordering::SeqCst)
    }
}

async fn log_in(dir: &Path) -> ImStateStore {
    let store = ImStateStore::open(dir.join("state.json")).unwrap();
    store.save_account(AccountRecord {
        channel_id: "slack".into(),
        account_id: "1".into(),
        display_name: None,
        data: serde_json::json!({}),
        updated_at: chrono::Utc::now(),
    }).await.unwrap();
    store
}

#[tokio::test]
async fn one_program_at_a_time_handles_the_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    log_in(dir).await;
    let (desktop, server) = (Program::new(dir, "dcd").await, Program::new(dir, "dc-server").await);
    assert!(desktop.check().await);
    assert!(!server.check().await);
    assert_eq!(server.host.other_owner().await.as_deref(), Some("dcd"));
    assert_eq!(desktop.host.other_owner().await, None);
    let error = server.host.start_channel("slack").await.unwrap_err().to_string();
    assert!(error.contains("dcd handles"), "{error}");

    // The service comes later: the owner lets go, and nobody else takes over.
    let service = try_service(dir).await.unwrap().unwrap();
    assert!(try_own(dir, "dcl im run").unwrap().is_none());
    assert!(!server.check().await);
    assert!(!desktop.check().await);
    let owner = try_own(dir, "dcl im run").unwrap().unwrap();
    assert!(!server.check().await);
    assert_eq!(server.host.other_owner().await.as_deref(), Some("dcl im run"));

    // It ends: exactly one of the others continues.
    drop(owner);
    drop(service);
    assert!(server.check().await);
    assert!(!desktop.check().await);
}

#[tokio::test]
async fn only_one_service_starts() {
    let dir = tempfile::tempdir().unwrap();
    let first = try_service(dir.path()).await.unwrap();
    assert!(first.is_some());
    assert!(try_service(dir.path()).await.unwrap().is_none());
    drop(first);
    assert!(try_service(dir.path()).await.unwrap().is_some());
}

#[tokio::test]
async fn the_owner_follows_logins_and_keeps_a_stopped_channel_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let program = Program::new(dir, "dcd").await;
    assert!(!program.check().await);
    let store = log_in(dir).await;
    assert!(program.check().await);
    program.host.hub.stop_channel("slack").await;
    assert!(!program.check().await);
    assert_eq!(program.channel.starts.load(Ordering::SeqCst), 1);
    program.host.start_channel("slack").await.unwrap();
    assert!(program.check().await);
    store.remove_account("slack", "1").await.unwrap();
    assert!(!program.check().await);
}

#[tokio::test]
async fn an_answer_survives_a_refused_edit_of_its_preview() {
    for (refused, expected) in [
        (0, vec!["edit"]),
        (1, vec!["edit", "edit"]),
        (2, vec!["edit", "edit", "send"]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let program = Program::new(dir.path(), "dcd").await;
        program.channel.refuse.store(refused, Ordering::SeqCst);
        let ch: Arc<dyn ImChannel> = program.channel.clone();
        let target = ChatTarget {
            channel_id: "slack".into(),
            account_id: "1".into(),
            chat_id: "D1".into(),
            thread_id: None,
        };
        let preview = DeliveryReceipt { message_id: "old".into(), sent_at: chrono::Utc::now() };
        let answer = OutboundMessage::text("the whole answer");
        program.host.hub.replace_preview(&ch, &target, preview, answer).await.unwrap();
        assert_eq!(*program.channel.log.lock().unwrap(), expected);
    }
}
