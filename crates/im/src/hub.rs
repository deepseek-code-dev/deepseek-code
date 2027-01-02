//! `ImHub`: shared, channel-agnostic IM runtime for `deepseek-code`.
//!
//! Responsibilities:
//! - Registry and lifecycle management of all built-in [`ImChannel`] instances.
//! - Inbound event pipeline: deduplication, sender allowlist & group-mention guard,
//!   pending notification flush, pending approval/question settlement, slash-command
//!   routing, and agent turn execution.
//! - Capability-driven degradation: streaming edit vs final reply, native buttons vs
//!   numbered text prompts, and reply overflow (> `max_reply_chars`) split by paragraph.

use crate::i18n::t;
use crate::inbound::{Inbox, RemoteFile};
use crate::agent_port::{
    AgentPort, AgentTurnEvent, BackgroundWork, ImRestartRequest, PermissionDecision, PromptInput, PromptMode,
    PromptOrigin, RestartSupport,
};
use crate::channel::{
    ActionButton, Attachment, AttachmentKind, ButtonMode, CardActionEvent, ChannelStatus,
    ChatTarget, ImChannel, InboundEvent, InboundMessage, LoginSession, OutboundMessage, StreamMode,
};
use crate::interactions::{
    format_approval_prompt, format_question_prompt, InteractionManager, InteractionResolution,
    INTERACTION_TTL_SECS,
};
use crate::router::{RouteOutcome, SessionRouter};
use crate::state::{ImStateStore, PendingNotification};
use crate::{ImError, ImResult};
use chrono::Utc;
use futures::StreamExt;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

const TYPING_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const STREAM_EDIT_MIN_INTERVAL: Duration = Duration::from_millis(600);
/// How long a turn's first reply waits for the acknowledgement to go out first.
const ACK_MAX_WAIT: Duration = Duration::from_secs(3);

/// Short replies sent as soon as a question arrives: (English, Chinese).
const WORKING_ACKS: [(&str, &str); 8] = [
    ("💭 Thinking…", "💭 思考中…"),
    ("⚙️ Processing…", "⚙️ 处理中…"),
    ("🔍 Looking into it…", "🔍 正在查看…"),
    ("🛠️ Working on it…", "🛠️ 正在处理…"),
    ("👀 Got it, one moment…", "👀 收到，稍等…"),
    ("👌 On it…", "👌 这就来…"),
    ("🧠 Let me think…", "🧠 让我想想…"),
    ("🚀 Getting started…", "🚀 开始处理…"),
];

fn working_ack() -> &'static str {
    let (en, zh) = WORKING_ACKS[rand::random::<usize>() % WORKING_ACKS.len()];
    t(en, zh)
}

/// How often finished background tasks are looked for.
/// Waits between restarts of a channel monitor that failed.
const RESTART_MIN: Duration = Duration::from_secs(5);
const RESTART_MAX: Duration = Duration::from_secs(300);
const BACKGROUND_POLL: Duration = Duration::from_secs(2);
/// A session without a turn for this long is looked at every 30 seconds.
const BACKGROUND_RECENT: Duration = Duration::from_secs(10 * 60);
const BACKGROUND_IDLE_POLLS: u32 = 15;
/// After this the session's results wait for its next message.
const BACKGROUND_WATCH: Duration = Duration::from_secs(24 * 60 * 60);

/// Where a session's last turn came from.
#[derive(Clone)]
struct Watched {
    target: ChatTarget,
    workspace_path: Option<PathBuf>,
    origin: Option<PromptOrigin>,
    since: Instant,
}

pub struct ImHub {
    calls: crate::calls::Calls,
    agent: Arc<dyn AgentPort>,
    state: Arc<ImStateStore>,
    interactions: Arc<InteractionManager>,
    router: Arc<SessionRouter>,
    channels: RwLock<HashMap<String, Arc<dyn ImChannel>>>,
    running: RwLock<HashMap<String, CancellationToken>>,
    /// Per-session execution mutex so concurrent IM messages on the same session
    /// queue cleanly instead of colliding on the session's OS execution lease.
    session_locks: RwLock<HashMap<String, Arc<Mutex<()>>>>,
    /// Sessions this process ran a turn for, whose background tasks are
    /// reported to the chat when they finish.
    watched: Mutex<HashMap<String, Watched>>,
    inbound_tx: mpsc::Sender<InboundEvent>,
    inbox: Inbox,
}

impl ImHub {
    /// Construct a new `ImHub` and spawn its background inbound event dispatcher.
    pub fn new(
        agent: Arc<dyn AgentPort>,
        state: Arc<ImStateStore>,
        attachments: PathBuf,
    ) -> Arc<Self> {
        Self::with_inbox(agent, state, Inbox::new(attachments))
    }

    fn with_inbox(agent: Arc<dyn AgentPort>, state: Arc<ImStateStore>, inbox: Inbox) -> Arc<Self> {
        let interactions = Arc::new(InteractionManager::new());
        let router = Arc::new(SessionRouter::new(agent.clone(), state.clone()));
        let (inbound_tx, mut inbound_rx) = mpsc::channel::<InboundEvent>(256);

        let hub = Arc::new(Self {
            calls: Default::default(),
            agent,
            state,
            interactions,
            router,
            channels: RwLock::new(HashMap::new()),
            running: RwLock::new(HashMap::new()),
            session_locks: RwLock::new(HashMap::new()),
            watched: Mutex::default(),
            inbound_tx,
            inbox,
        });

        let hub_bg = hub.clone();
        tokio::spawn(async move {
            while let Some(event) = inbound_rx.recv().await {
                let h = hub_bg.clone();
                tokio::spawn(async move {
                    h.handle_event(event).await;
                });
            }
        });

        let watcher = Arc::downgrade(&hub);
        tokio::spawn(async move {
            for poll in 0u32.. {
                tokio::time::sleep(BACKGROUND_POLL).await;
                let Some(hub) = watcher.upgrade() else { break };
                hub.report_background_work(poll % BACKGROUND_IDLE_POLLS == 0).await;
            }
        });

        hub
    }

    /// Looks at the watched sessions that are not running a turn.
    async fn report_background_work(self: &Arc<Self>, idle_too: bool) {
        let sessions: Vec<(String, Watched)> = {
            let mut watched = self.watched.lock().await;
            watched.retain(|_, watch| watch.since.elapsed() < BACKGROUND_WATCH);
            watched
                .iter()
                .filter(|(_, watch)| idle_too || watch.since.elapsed() < BACKGROUND_RECENT)
                .map(|(session, watch)| (session.clone(), watch.clone()))
                .collect()
        };
        for (session, watch) in sessions {
            // A running turn reads its own results; look again after it.
            if self.session_lock(&session).await.try_lock().is_err() {
                continue;
            }
            let work = match self.agent.background_work(&session).await {
                Ok(work) => work,
                Err(err) => {
                    tracing::warn!(module = "IM_Hub", "Failed to look for finished background tasks: {err}");
                    self.watched.lock().await.remove(&session);
                    continue;
                }
            };
            if work.notices.is_empty() && !work.waiting {
                continue;
            }
            // Taken out until its turn ends, so it is not reported twice.
            self.watched.lock().await.remove(&session);
            let hub = self.clone();
            tokio::spawn(async move {
                if let Err(err) = hub.deliver_background_work(session, watch, work).await {
                    tracing::warn!(module = "IM_Hub", "Failed to report a finished background task: {err}");
                }
            });
        }
    }

    async fn deliver_background_work(
        &self,
        session_id: String,
        watch: Watched,
        work: BackgroundWork,
    ) -> ImResult<()> {
        let ch = self.get_channel(&watch.target.channel_id).await?;
        // Where replies are counted, the model's answer says it alone.
        let answered = work.waiting && ch.capabilities().reply_window_quota.is_some();
        if !work.notices.is_empty() && !answered {
            if let Err(err) = self.notify(&watch.target, work.notices.join("\n"), None).await {
                tracing::warn!(module = "IM_Hub", "Failed to send a background task notice: {err}");
            }
        }
        if !work.waiting {
            self.watched.lock().await.insert(session_id, watch);
            return Ok(());
        }
        let max_reply_chars = self.state.read(|s| s.settings.max_reply_chars).await;
        self.execute_turn(
            ch,
            watch.target,
            session_id,
            PromptInput {
                text: String::new(),
                attachments: Vec::new(),
                mode: PromptMode::Waiting,
                workspace_path: watch.workspace_path,
                quote_text: None,
                origin: watch.origin,
            },
            max_reply_chars,
            None,
        )
        .await
    }

    pub fn state(&self) -> &Arc<ImStateStore> {
        &self.state
    }

    pub fn set_call_transcriber(&self, engine: Arc<dyn crate::calls::Transcriber>) {
        self.calls.set_engine(engine);
    }

    /// Without one, calls are only transcribed.
    pub fn set_call_voice(&self, voice: Arc<dyn crate::calls::VoiceEngine>) {
        self.calls.set_voice(voice);
    }

    pub(crate) fn agent(&self) -> Arc<dyn AgentPort> {
        self.agent.clone()
    }

    pub(crate) async fn call_route(&self, target: &ChatTarget) -> ImResult<RouteOutcome> {
        self.router.route(target, "join", false).await
    }

    pub(crate) async fn call_directory(&self, id: &str) -> ImResult<PathBuf> {
        self.agent.call_directory(id).await
    }

    /// Inject an externally received event (e.g. from an HTTP webhook endpoint for
    /// Feishu, Lark, or DingTalk) into the unified `ImHub` processing pipeline.
    pub async fn inject_event(&self, event: InboundEvent) -> ImResult<()> {
        self.inbound_tx
            .send(event)
            .await
            .map_err(|_| ImError::Protocol("IM hub inbound channel closed".into()))
    }

    pub async fn register_channel(&self, channel: Arc<dyn ImChannel>) {
        self.channels
            .write()
            .await
            .insert(channel.id().to_string(), channel);
    }

    pub async fn get_channel(&self, channel_id: &str) -> ImResult<Arc<dyn ImChannel>> {
        self.channels
            .read()
            .await
            .get(channel_id)
            .cloned()
            .ok_or_else(|| ImError::ChannelNotFound(channel_id.to_string()))
    }

    pub async fn list_statuses(&self) -> Vec<ChannelStatus> {
        let channels: Vec<_> = self.channels.read().await.values().cloned().collect();
        let mut statuses = Vec::with_capacity(channels.len());
        for ch in channels {
            statuses.push(ch.status().await);
        }
        statuses.sort_by(|a, b| a.channel_id.cmp(&b.channel_id));
        statuses
    }

    /// Start a registered channel's inbound monitor loop (idempotent: stops any prior run).
    pub async fn start_channel(&self, channel_id: &str) -> ImResult<()> {
        let ch = self.get_channel(channel_id).await?;
        self.stop_channel(channel_id).await;
        self.calls.start_channel(channel_id);

        let cancel = CancellationToken::new();
        self.running
            .write()
            .await
            .insert(channel_id.to_string(), cancel.clone());

        let tx = self.inbound_tx.clone();
        let cid = channel_id.to_string();
        tokio::spawn(async move {
            let mut wait = RESTART_MIN;
            loop {
                let began = tokio::time::Instant::now();
                let Err(err) = ch.start(tx.clone(), cancel.clone()).await else {
                    return;
                };
                tracing::error!(module = "IM_Hub", channel = %cid, "Channel monitor exited with error: {err}");
                // A missing or refused login needs a person, not another try.
                if matches!(
                    err,
                    ImError::AuthRequired(_)
                        | ImError::AccountNotFound(_)
                        | ImError::Unsupported
                        | ImError::HttpStatus(401 | 403)
                ) {
                    return;
                }
                if began.elapsed() > RESTART_MAX {
                    wait = RESTART_MIN;
                }
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(wait) => {}
                }
                wait = (wait * 2).min(RESTART_MAX);
            }
        });
        Ok(())
    }

    /// Stop a running channel monitor loop.
    pub async fn stop_channel(&self, channel_id: &str) {
        self.calls.stop_channel(channel_id).await;
        if let Some(cancel) = self.running.write().await.remove(channel_id) {
            cancel.cancel();
        }
    }

    /// Start an interactive QR login flow on the given channel.
    pub async fn start_login(&self, channel_id: &str) -> ImResult<LoginSession> {
        let ch = self.get_channel(channel_id).await?;
        ch.start_login().await
    }

    /// Disconnect a channel and stop its monitor.
    pub async fn disconnect_channel(&self, channel_id: &str) -> ImResult<()> {
        self.stop_channel(channel_id).await;
        let ch = self.get_channel(channel_id).await?;
        ch.disconnect().await
    }

    /// Proactively notify a target chat. If the channel rejects with
    /// [`ImError::ReplyWindowClosed`], queue the notification for delivery when
    /// the user next writes.
    pub async fn notify(
        &self,
        target: &ChatTarget,
        text: String,
        file_path: Option<PathBuf>,
    ) -> ImResult<bool> {
        let ch = self.get_channel(&target.channel_id).await?;
        let mut msg = OutboundMessage {
            text: text.clone(),
            proactive: true,
            ..Default::default()
        };
        if let Some(ref p) = file_path {
            if !ch.capabilities().supports_media_send {
                return Err(ImError::Unsupported);
            }
            if !p.is_file() {
                return Err(ImError::Protocol(format!(
                    "attachment not found: {}",
                    p.display()
                )));
            }
            msg.attachments.push(Attachment {
                kind: AttachmentKind::from_path(p),
                path: p.clone(),
                filename: p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string(),
                mime_type: None,
                transcript: None,
            });
        }

        match ch.send(target, msg).await {
            Ok(_) => Ok(true),
            Err(ImError::ReplyWindowClosed(_)) => {
                self.state
                    .enqueue_pending_notification(PendingNotification {
                        id: uuid::Uuid::new_v4().to_string(),
                        target: target.clone(),
                        text,
                        file_path,
                        created_at: Utc::now(),
                    })
                    .await?;
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    async fn handle_event(self: Arc<Self>, event: InboundEvent) {
        let result = match event {
            InboundEvent::Message(msg) => self.handle_message(msg, Vec::new()).await,
            InboundEvent::Media(msg, files) => self.handle_message(msg, files).await,
            InboundEvent::CardAction(action) => self.handle_card_action(action).await,
            InboundEvent::AuthStateChanged { channel_id, state } => {
                tracing::info!(module = "IM_Hub", channel = %channel_id, ?state, "Channel auth state changed");
                Ok(())
            }
        };
        if let Err(err) = result {
            tracing::error!(module = "IM_Hub", "Failed to handle inbound event: {err}");
        }
    }

    async fn handle_card_action(&self, action: CardActionEvent) -> ImResult<()> {
        if !self.state.read(|s| {
            s.settings.allows_sender(&action.target.channel_id, &action.sender_id)
        }).await {
            return Ok(());
        }
        let conv_key = action.target.conversation_key();
        // Callback format: "approve|<request_id>|allow|deny|cancel"
        let parts: Vec<&str> = action.callback_data.split('|').collect();
        if parts.len() == 3 && parts[0] == "approve" {
            let decision = match parts[2] {
                "allow" => PermissionDecision::AllowOnce,
                "allow_session" => PermissionDecision::AllowSession,
                "deny" => PermissionDecision::Deny,
                _ => PermissionDecision::Cancel,
            };
            if let Some(InteractionResolution::Approval {
                session_id,
                request_id,
                decision,
            }) = self
                .interactions
                .resolve_approval_callback(&conv_key, parts[1], decision)
                .await
            {
                if decision == PermissionDecision::AllowSession {
                    self.router.allow_all(&session_id).await;
                }
                self.agent
                    .respond_permission(&session_id, &request_id, decision)
                    .await?;
                let ch = self.get_channel(&action.target.channel_id).await?;
                let ack = approval_ack(decision);
                let _ = ch.send(&action.target, OutboundMessage::text(ack)).await;
            }
        }
        Ok(())
    }

    /// Nobody can answer an expired approval any more. Deny it, or the turn
    /// would wait forever and hold back every later message of the session.
    fn deny_when_expired(
        &self,
        ch: Arc<dyn ImChannel>,
        target: ChatTarget,
        conv_key: String,
        session_id: String,
        request_id: String,
    ) {
        let (agent, interactions) = (self.agent.clone(), self.interactions.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(INTERACTION_TTL_SECS as u64)).await;
            if !interactions.expire(&conv_key, &request_id).await {
                return;
            }
            let denied = agent
                .respond_permission(&session_id, &request_id, PermissionDecision::Expired)
                .await;
            if let Err(err) = denied {
                tracing::warn!(module = "IM_Hub", "Failed to deny an expired approval: {err}");
            }
            let text = t(
                "⌛ Nobody answered the approval in time, so the tool call did not run. Send a message to continue.",
                "⌛ 审批超时未回复，这次工具调用没有执行。发消息即可继续。",
            );
            let _ = ch.send(&target, OutboundMessage::text(text)).await;
        });
    }

    async fn handle_message(&self, mut msg: InboundMessage, files: Vec<RemoteFile>) -> ImResult<()> {
        let channel_id = &msg.target.channel_id;
        let ch = self.get_channel(channel_id).await?;

        // 1. Deduplicate replayed messages
        // Telegram IDs in particular are only unique in one chat.
        let conv_key = msg.target.conversation_key();
        let seen_id = if files.is_empty() {
            msg.message_id.clone()
        } else {
            format!("{conv_key}:{}:{}", msg.sender_id, msg.message_id)
        };
        if self.state.mark_seen(channel_id, &seen_id).await? {
            tracing::debug!(module = "IM_Hub", channel = %channel_id, msg_id = %msg.message_id, "Dropping duplicate message");
            return Ok(());
        }

        // 2. Sender allowlist & group-mention policy
        let (allowed, require_mention, max_reply_chars) = self
            .state
            .read(|s| {
                let ok = s.settings.allows_sender(channel_id, &msg.sender_id);
                (ok, s.settings.group_require_mention, s.settings.max_reply_chars)
            })
            .await;

        if !allowed {
            tracing::warn!(module = "IM_Hub", channel = %channel_id, sender = %msg.sender_id, "Blocked unauthorized sender");
            return Ok(());
        }
        if msg.is_group && require_mention && !msg.mentioned_bot {
            return Ok(());
        }

        // A failed attachment must not turn its caption into a command or approval.
        let has_media = !files.is_empty() || !msg.attachments.is_empty();
        if let Some(text) = (!has_media).then(|| ch.guide(&msg)).flatten() {
            return self.send_and_cache(&ch, &msg.target, OutboundMessage::text(text)).await.map(|_| ());
        }
        if !has_media && crate::calls::Command::parse(&msg.text).is_some()
            && (ch.calls().is_some() || (msg.is_group && msg.mentioned_bot))
        {
            return self.calls.command(self, ch, &msg).await;
        }
        let mut arrived = false;
        let mut routed = None;
        if !files.is_empty() {
            // The files belong to the session they were sent to, even if the
            // chat switches to another one before they have arrived.
            let route = self.router.route(&msg.target, &msg.text, true).await?;
            let RouteOutcome::Prompt { session_id, .. } = &route else {
                return Ok(());
            };
            let session = session_id.clone();
            routed = Some(route);
            let notice = crate::inbound::slow_notice(&files);
            arrived = notice.is_some();
            if let Some(notice) = notice {
                let _ = self.send_and_cache(&ch, &msg.target, OutboundMessage::text(notice)).await;
            }
            if let Some(warning) = self.inbox.receive(&self.state, &session, &mut msg, files).await {
                arrived = false;
                if self.send_and_cache(&ch, &msg.target, OutboundMessage::text(warning)).await.is_err() {
                    tracing::warn!(module = "IM_Hub", "Could not send attachment failure notice");
                }
                if msg.text.trim().is_empty() && msg.attachments.is_empty() {
                    return Ok(());
                }
            }
        }

        // 3. Flush any pending proactive notifications now that reply window is open
        // A queue that cannot be saved must not cost the user this message.
        if let Err(error) =
            Self::flush_pending_notifications(&self.state, ch.as_ref(), &msg.target).await
        {
            tracing::warn!(module = "IM_Hub", %error, "Pending notifications not saved");
        }

        // 4. If a pending approval/question exists and user sent text, settle it first
        if !has_media && !msg.text.trim().is_empty() {
            if let Some(resolution) = self
                .interactions
                .try_resolve_text(&conv_key, &msg.text)
                .await
            {
                match resolution {
                    InteractionResolution::Approval {
                        session_id,
                        request_id,
                        decision,
                    } => {
                        if decision == PermissionDecision::AllowSession {
                            self.router.allow_all(&session_id).await;
                        }
                        self.agent
                            .respond_permission(&session_id, &request_id, decision)
                            .await?;
                        let ack = approval_ack(decision);
                        let _ = ch.send(&msg.target, OutboundMessage::text(ack)).await;
                        return Ok(());
                    }
                    InteractionResolution::Question {
                        session_id,
                        request_id,
                        answer,
                    } => {
                        self.agent
                            .respond_question(&session_id, &request_id, answer)
                            .await?;
                        let _ = ch
                            .send(&msg.target, OutboundMessage::text(t("✅ Got your answer, continuing…", "✅ 已收到你的回答，继续执行中…")))
                            .await;
                        return Ok(());
                    }
                    InteractionResolution::Reprompt(prompt) => {
                        let _ = ch.send(&msg.target, OutboundMessage::text(prompt)).await;
                        return Ok(());
                    }
                }
            }
        }

        // 5. Route slash commands vs agent prompt
        let route = match routed {
            Some(route) => route,
            None => self.router.route(&msg.target, &msg.text, has_media).await?,
        };
        match route {
            RouteOutcome::Reply(reply) => {
                self.send_and_cache(&ch, &msg.target, OutboundMessage::text(reply))
                    .await?;
                Ok(())
            }
            RouteOutcome::Prompt {
                session_id,
                workspace_path,
                mode,
                notice,
            } => {
                if let Some(n) = notice {
                    let _ = self
                        .send_and_cache(&ch, &msg.target, OutboundMessage::text(n))
                        .await;
                }

                // Answer at once; the model may need minutes. Sent in the
                // background so it neither delays nor fails the turn.
                let busy = self.session_lock(&session_id).await.try_lock().is_err();
                let ack = if arrived && busy {
                    t(
                        "✅ File received. Queued, starting after the current reply…",
                        "✅ 文件接收完成，已排队，当前回复完成后开始处理…",
                    )
                } else if arrived {
                    t("✅ File received, working on it…", "✅ 文件接收完成，开始处理…")
                } else if busy {
                    t(
                        "⏳ Queued, starting after the current reply…",
                        "⏳ 已排队，当前回复完成后开始处理…",
                    )
                } else {
                    working_ack()
                };
                let (ack_ch, ack_target) = (ch.clone(), msg.target.clone());
                let ack = tokio::spawn(async move {
                    if let Err(err) = ack_ch.send(&ack_target, OutboundMessage::text(ack)).await {
                        tracing::warn!(module = "IM_Hub", "Failed to send acknowledgement: {err}");
                    }
                });

                // Resolve quote text if channel only gave us quote_message_id
                let quote_text = match (&msg.quote_text, &msg.quote_message_id) {
                    (Some(t), _) if !t.is_empty() => Some(t.clone()),
                    (_, Some(qid)) => self
                        .state
                        .lookup_sent(&conv_key, qid)
                        .await
                        .map(|r| r.text),
                    _ => None,
                };

                let quote_text = if msg.mentioned_bot && msg.is_group && self.state.read(|s| {
                    s.settings.names_sender(&msg.target.channel_id, &msg.sender_id)
                }).await {
                    match (self.calls.quote(&msg.target, &session_id), quote_text) {
                        (Some(call), Some(quoted)) => Some(format!("{quoted}\n\n{call}")),
                        (call, quoted) => call.or(quoted),
                    }
                } else {
                    quote_text
                };
                let prompt_origin = PromptOrigin {
                    channel_id: msg.target.channel_id.clone(),
                    account_id: msg.target.account_id.clone(),
                    is_group: msg.is_group,
                    sender_id: msg.sender_id.clone(),
                    sender_name: msg.sender_name.clone(),
                };

                self.execute_turn(
                    ch,
                    msg.target,
                    session_id,
                    PromptInput {
                        text: msg.text,
                        attachments: msg.attachments,
                        mode,
                        workspace_path,
                        quote_text,
                        origin: Some(prompt_origin),
                    },
                    max_reply_chars,
                    Some(ack),
                )
                .await
            }
        }
    }

    async fn session_lock(&self, session_id: &str) -> Arc<Mutex<()>> {
        if let Some(lock) = self.session_locks.read().await.get(session_id) {
            return lock.clone();
        }
        let mut locks = self.session_locks.write().await;
        locks
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    async fn execute_turn(
        &self,
        ch: Arc<dyn ImChannel>,
        target: ChatTarget,
        session_id: String,
        input: PromptInput,
        max_reply_chars: usize,
        ack: Option<tokio::task::JoinHandle<()>>,
    ) -> ImResult<()> {
        let lock = self.session_lock(&session_id).await;
        let _session_guard = lock.lock_owned().await;

        // Nobody just wrote, so the channel may have no message to reply to.
        let background = input.mode == PromptMode::Waiting;
        let outbound = |text: String| OutboundMessage {
            text,
            proactive: background,
            ..Default::default()
        };
        let watch = Watched {
            target: target.clone(),
            workspace_path: input.workspace_path.clone(),
            origin: input.origin.clone(),
            since: Instant::now(),
        };

        let caps = ch.capabilities();
        let conv_key = target.conversation_key();

        // Spawn periodic typing refresh if supported
        let typing_cancel = CancellationToken::new();
        if caps.supports_typing {
            let ch_t = ch.clone();
            let target_t = target.clone();
            let cancel_t = typing_cancel.clone();
            tokio::spawn(async move {
                let _ = ch_t.set_typing(&target_t, true).await;
                let mut tick = tokio::time::interval(TYPING_REFRESH_INTERVAL);
                tick.tick().await;
                loop {
                    tokio::select! {
                        _ = cancel_t.cancelled() => {
                            let _ = ch_t.set_typing(&target_t, false).await;
                            break;
                        }
                        _ = tick.tick() => {
                            let _ = ch_t.set_typing(&target_t, true).await;
                        }
                    }
                }
            });
        }

        let workspace_for_restart = input.workspace_path.clone();
        // The acknowledgement counts against limited reply windows (QQ: 4).
        let mut intermediate_sent = usize::from(ack.is_some() && caps.reply_window_quota.is_some());
        let started = self.agent.prompt(&session_id, input).await;
        if let Some(ack) = ack {
            let _ = tokio::time::timeout(ACK_MAX_WAIT, ack).await;
        }
        let mut stream = match started {
            Ok(s) => s,
            Err(err) => {
                typing_cancel.cancel();
                if background {
                    // The result stays queued for the session's next turn.
                    return Err(err);
                }
                let _ = ch
                    .send(&target, outbound(crate::tf!("❌ Failed: {err}", "❌ 执行失败：{err}")))
                    .await;
                return Err(err);
            }
        };

        let mut accumulated = String::new();
        let mut completed = false;
        let mut restart_requested: Option<(bool, Option<String>)> = None;
        let mut live_receipt = None;
        let mut last_edit = Instant::now() - STREAM_EDIT_MIN_INTERVAL;
        // Mid-turn intermediate progress budget (bounded on quota-limited channels like WeChat).
        let max_intermediate = if caps.reply_window_quota.is_some() { 3usize } else { 12usize };
        let mut flushed_any_intermediate = false;

        while let Some(ev) = stream.next().await {
            match ev {
                AgentTurnEvent::TextDelta(delta) => {
                    accumulated.push_str(&delta);
                    if caps.stream_mode != StreamMode::None
                        && last_edit.elapsed() >= STREAM_EDIT_MIN_INTERVAL
                        && !accumulated.trim().is_empty()
                    {
                        let limit = caps.max_text_chars.min(max_reply_chars);
                        let mut preview = ch.format_stream_reply(&accumulated, limit)
                            .and_then(|parts| parts.into_iter().next())
                            .unwrap_or_else(|| outbound(truncate_chars(&accumulated, limit)));
                        preview.proactive = background;
                        match &live_receipt {
                            None => {
                                if let Ok(r) = ch.send(&target, preview).await {
                                    live_receipt = Some(r);
                                }
                            }
                            Some(r) => {
                                let _ = ch.edit(&target, r, preview).await;
                            }
                        }
                        last_edit = Instant::now();
                    }
                }
                AgentTurnEvent::ThinkingDelta(_) => {
                    // Explicitly filtered out from IM replies (mirrors dsh-wechat POSTMORTEM).
                }
                AgentTurnEvent::ToolStarted { .. } => {
                    // On non-streaming channels (e.g. WeChat), flush any real intermediate
                    // assistant explanation written before a tool call, but do NOT send
                    // synthetic tool-status notifications.
                    if caps.stream_mode == StreamMode::None && intermediate_sent < max_intermediate {
                        let pending_text = accumulated.trim().to_string();
                        if !pending_text.is_empty() {
                            let to_send = truncate_chars(&pending_text, caps.max_text_chars.min(max_reply_chars));
                            if self.send_and_cache(&ch, &target, outbound(to_send)).await.is_ok() {
                                accumulated.clear();
                                intermediate_sent += 1;
                                flushed_any_intermediate = true;
                            }
                        }
                    }
                }
                AgentTurnEvent::ApprovalRequested {
                    request_id,
                    tool_use_id,
                    tool_name,
                    input,
                } => {
                    // If user previously selected option 3 for THIS session, auto-approve immediately.
                    if self.router.allows_all(&session_id).await {
                        let _ = self
                            .agent
                            .respond_permission(&session_id, &request_id, PermissionDecision::AllowOnce)
                            .await;
                        continue;
                    }
                    self.interactions
                        .register_approval(
                            conv_key.clone(),
                            session_id.clone(),
                            request_id.clone(),
                            tool_use_id,
                            tool_name.clone(),
                            input.clone(),
                        )
                        .await;
                    let mut out = outbound(format_approval_prompt(&tool_name, &input));
                    if caps.buttons == ButtonMode::NativeCallback {
                        out.buttons = vec![
                            ActionButton {
                                label: t("Allow once", "允许一次").into(),
                                callback_data: format!("approve|{request_id}|allow"),
                                primary: true,
                                danger: false,
                            },
                            ActionButton {
                                label: t("Allow all this session", "本会话全部允许").into(),
                                callback_data: format!("approve|{request_id}|allow_session"),
                                primary: false,
                                danger: false,
                            },
                            ActionButton {
                                label: t("Deny", "拒绝").into(),
                                callback_data: format!("approve|{request_id}|deny"),
                                primary: false,
                                danger: true,
                            },
                        ];
                    }
                    let _ = ch.send(&target, out).await;
                    self.deny_when_expired(ch.clone(), target.clone(), conv_key.clone(), session_id.clone(), request_id);
                }
                AgentTurnEvent::QuestionRequested {
                    request_id,
                    tool_use_id,
                    question,
                    options,
                    multi_select,
                } => {
                    self.interactions
                        .register_question(
                            conv_key.clone(),
                            session_id.clone(),
                            request_id,
                            tool_use_id,
                            question.clone(),
                            options.clone(),
                            multi_select,
                        )
                        .await;
                    let text = format_question_prompt(&question, &options, multi_select);
                    let _ = ch.send(&target, outbound(text)).await;
                }
                AgentTurnEvent::TurnCompleted { full_text, .. } => {
                    completed = true;
                    if !flushed_any_intermediate && !full_text.trim().is_empty() {
                        accumulated = full_text;
                    }
                    break;
                }
                AgentTurnEvent::RestartRequested {
                    auto_continue,
                    reason,
                } => {
                    restart_requested = Some((auto_continue, reason));
                }
                AgentTurnEvent::TurnFailed { error } => {
                    accumulated = crate::tf!("❌ Error: {error}", "❌ 执行出错：{error}");
                    break;
                }
                AgentTurnEvent::TurnStarted { .. }
                | AgentTurnEvent::ToolFinished { .. } => {}
            }
        }

        typing_cancel.cancel();
        // Drop the turn stream explicitly so any ExecutionLease held by the stream
        // is released before `_session_guard` wakes the next queued turn.
        drop(stream);
        let _ = self.interactions.clear(&conv_key).await;
        self.watched
            .lock()
            .await
            .insert(session_id.clone(), Watched { since: Instant::now(), ..watch });

        let final_text = accumulated.trim().to_string();
        if !final_text.is_empty() {
            let effective_limit = caps.max_text_chars.min(max_reply_chars);
            let custom = if caps.stream_mode != StreamMode::None {
                ch.format_stream_reply(&final_text, effective_limit)
            } else if completed {
                ch.format_final_reply(&final_text, effective_limit)
            } else {
                None
            };
            if let Some(messages) = custom {
                for mut msg in messages {
                    msg.proactive = background;
                    if let Some(receipt) = live_receipt.take() {
                        self.replace_preview(&ch, &target, receipt, msg).await?;
                    } else {
                        self.send_and_cache(&ch, &target, msg).await?;
                    }
                }
            } else {
                if final_text.chars().count() > effective_limit {
                    let chunks = split_by_paragraphs(&final_text, effective_limit);
                    if let Some(receipt) = live_receipt {
                        let mut iter = chunks.into_iter();
                        if let Some(first) = iter.next() {
                            let _ = ch.edit(&target, &receipt, outbound(first.clone())).await;
                            let _ = self
                                .state
                                .record_sent(&conv_key, receipt.message_id, first)
                                .await;
                            for chunk in iter {
                                self.send_and_cache(&ch, &target, outbound(chunk))
                                    .await?;
                            }
                        }
                    } else {
                        for chunk in chunks {
                            self.send_and_cache(&ch, &target, outbound(chunk))
                                .await?;
                        }
                    }
                } else if let Some(receipt) = live_receipt {
                    let _ = ch.edit(&target, &receipt, outbound(final_text.clone())).await;
                    let _ = self
                        .state
                        .record_sent(&conv_key, receipt.message_id, final_text)
                        .await;
                } else {
                    self.send_and_cache(&ch, &target, outbound(final_text))
                        .await?;
                }
            }
        }

        if let Some((auto_continue, reason)) = restart_requested {
            let req = ImRestartRequest {
                target: target.clone(),
                session_id: Some(session_id.clone()),
                workspace_path: workspace_for_restart,
                auto_continue,
                reason,
            };
            match self.agent.request_restart(req).await? {
                RestartSupport::Scheduled => {
                    let notice = if auto_continue {
                        t(
                            "🔄 Restarting `dcl im run`… will automatically continue this session once back online.",
                            "🔄 正在重启 `dcl im run`，重启完成后将自动继续当前会话…",
                        )
                    } else {
                        t("🔄 Restarting `dcl im run`…", "🔄 正在重启 `dcl im run`…")
                    };
                    let _ = self
                        .send_and_cache(&ch, &target, outbound(notice.into()))
                        .await;
                }
                RestartSupport::Unsupported(msg) => {
                    let _ = self
                        .send_and_cache(&ch, &target, outbound(msg))
                        .await;
                }
            }
        }

        Ok(())
    }

    /// Execute the post-restart notification or automatic `/continue` turn after a
    /// `dcl im run` process relaunches from a saved [`ImRestartRequest`].
    pub async fn handle_post_restart(&self, req: ImRestartRequest) -> ImResult<()> {
        let ch = self.get_channel(&req.target.channel_id).await?;
        let max_reply_chars = self.state.read(|s| s.settings.max_reply_chars).await;
        if req.auto_continue {
            if let Some(session_id) = req.session_id {
                let notice = t(
                    "✅ `dcl im run` restarted; continuing this session…",
                    "✅ `dcl im run` 已重启完成，正在自动继续当前会话…",
                );
                let _ = self
                    .send_and_cache(&ch, &req.target, OutboundMessage::text(notice))
                    .await;
                let prompt_text = match req.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(reason) => format!(
                        "Restart complete ({reason}). Please continue the previous task."
                    ),
                    None => "Restart complete. Please continue the previous task.".to_string(),
                };
                return self
                    .execute_turn(
                        ch,
                        req.target,
                        session_id,
                        PromptInput {
                            text: prompt_text,
                            attachments: Vec::new(),
                            mode: PromptMode::Queue,
                            workspace_path: req.workspace_path,
                            quote_text: None,
                            origin: None,
                        },
                        max_reply_chars,
                        None,
                    )
                    .await;
            }
        }
        let notice = t(
            "✅ `dcl im run` restarted and ready; waiting for your input.",
            "✅ `dcl im run` 已重启完成，等待你的输入。",
        );
        if self
            .send_and_cache(&ch, &req.target, OutboundMessage::text(notice))
            .await
            .is_err()
        {
            let _ = self
                .state
                .enqueue_pending_notification(PendingNotification {
                    id: uuid::Uuid::new_v4().to_string(),
                    target: req.target,
                    text: notice.to_string(),
                    file_path: None,
                    created_at: Utc::now(),
                })
                .await;
        }
        Ok(())
    }

    /// Puts the first part of the answer in place of the streamed preview.
    /// Editing again is harmless. If it stays refused, a new message keeps the
    /// answer: the preview may hold only a part of it.
    pub(crate) async fn replace_preview(
        &self,
        ch: &Arc<dyn ImChannel>,
        target: &ChatTarget,
        receipt: crate::channel::DeliveryReceipt,
        msg: OutboundMessage,
    ) -> ImResult<()> {
        let mut edited = ch.edit(target, &receipt, msg.clone()).await;
        if edited.is_err() {
            tokio::time::sleep(STREAM_EDIT_MIN_INTERVAL).await;
            edited = ch.edit(target, &receipt, msg.clone()).await;
        }
        if edited.is_err() {
            return self.send_and_cache(ch, target, msg).await;
        }
        let key = target.conversation_key();
        let _ = self.state.record_sent(&key, receipt.message_id, msg.text).await;
        Ok(())
    }

    async fn send_and_cache(
        &self,
        ch: &Arc<dyn ImChannel>,
        target: &ChatTarget,
        msg: OutboundMessage,
    ) -> ImResult<()> {
        let text_copy = msg.text.clone();
        let file_path = msg.attachments.first().map(|file| file.path.clone());
        let receipt = match ch.send(target, msg).await {
            Ok(receipt) => receipt,
            // Kept for when the user writes next, like any notification.
            Err(ImError::ReplyWindowClosed(_)) if !text_copy.is_empty() || file_path.is_some() => {
                return self
                    .state
                    .enqueue_pending_notification(PendingNotification {
                        id: uuid::Uuid::new_v4().to_string(),
                        target: target.clone(),
                        text: text_copy,
                        file_path,
                        created_at: Utc::now(),
                    })
                    .await;
            }
            Err(err) => return Err(err),
        };
        if !text_copy.is_empty() {
            let _ = self
                .state
                .record_sent(&target.conversation_key(), receipt.message_id, text_copy)
                .await;
        }
        Ok(())
    }

    pub(crate) async fn flush_pending_notifications(
        state: &ImStateStore,
        ch: &dyn ImChannel,
        target: &ChatTarget,
    ) -> ImResult<()> {
        let mut due = state.drain_pending_for(target).await?.into_iter();
        while let Some(notif) = due.next() {
            let mut msg = OutboundMessage::text(notif.text.clone());
            if let Some(ref p) = notif.file_path {
                // Never deliver a caption alone or follow a replacement symlink.
                if !p.symlink_metadata().is_ok_and(|m| m.is_file()) {
                    tracing::warn!(module = "IM_Hub", "Skipping unavailable queued attachment");
                    continue;
                }
                msg.attachments.push(Attachment {
                    kind: AttachmentKind::from_path(p),
                    path: p.clone(),
                    filename: p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file")
                        .to_string(),
                    mime_type: None,
                    transcript: None,
                });
            }
            match ch.send(target, msg).await {
                Err(ImError::ReplyWindowClosed(_)) => {
                    // The rest was drained too. Restore it in order without resetting its age.
                    return state
                        .enqueue_pending_batch(std::iter::once(notif).chain(due))
                        .await;
                }
                Err(_) => tracing::warn!(module = "IM_Hub", "Queued delivery not confirmed"),
                Ok(_) => {}
            }
        }
        Ok(())
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// Split `s` into chunks each at most `max_chars` Unicode scalar values long,
/// preferring paragraph boundaries (`\n\n`), then single line boundaries (`\n`),
/// and finally falling back to hard character boundaries for oversized lines.
fn split_by_paragraphs(s: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 || s.chars().count() <= max_chars {
        return vec![s.to_string()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    let flush = |chunks: &mut Vec<String>, current: &mut String, current_len: &mut usize| {
        if !current.is_empty() {
            chunks.push(std::mem::take(current));
            *current_len = 0;
        }
    };

    for raw_para in s.split("\n\n") {
        let para = raw_para.trim_matches('\n');
        if para.is_empty() {
            continue;
        }
        let para_len = para.chars().count();

        if para_len <= max_chars {
            if current_len == 0 {
                current.push_str(para);
                current_len = para_len;
            } else if current_len + 2 + para_len <= max_chars {
                current.push_str("\n\n");
                current.push_str(para);
                current_len += 2 + para_len;
            } else {
                flush(&mut chunks, &mut current, &mut current_len);
                current.push_str(para);
                current_len = para_len;
            }
            continue;
        }

        // Single paragraph exceeds `max_chars`: flush current and split by line.
        flush(&mut chunks, &mut current, &mut current_len);
        for line in para.split('\n') {
            let line_len = line.chars().count();
            if line_len <= max_chars {
                if current_len == 0 {
                    current.push_str(line);
                    current_len = line_len;
                } else if current_len + 1 + line_len <= max_chars {
                    current.push('\n');
                    current.push_str(line);
                    current_len += 1 + line_len;
                } else {
                    flush(&mut chunks, &mut current, &mut current_len);
                    current.push_str(line);
                    current_len = line_len;
                }
            } else {
                flush(&mut chunks, &mut current, &mut current_len);
                for piece in chunk_text(line, max_chars) {
                    chunks.push(piece);
                }
            }
        }
        flush(&mut chunks, &mut current, &mut current_len);
    }

    flush(&mut chunks, &mut current, &mut current_len);
    if chunks.is_empty() {
        chunks.push(s.to_string());
    }
    chunks
}

fn chunk_text(s: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 {
        return vec![s.to_string()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut count = 0;
    for ch in s.chars() {
        current.push(ch);
        count += 1;
        if count >= max_chars {
            chunks.push(std::mem::take(&mut current));
            count = 0;
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn approval_ack(decision: PermissionDecision) -> &'static str {
    match decision {
        PermissionDecision::AllowOnce => t("✅ Tool call allowed.", "✅ 已允许该工具调用。"),
        PermissionDecision::AllowSession => t(
            "✅ Allowed; later tool calls in this session run without asking.",
            "✅ 已允许，本会话后续工具调用将自动放行。",
        ),
        PermissionDecision::Deny | PermissionDecision::Expired => t("❌ Tool call denied.", "❌ 已拒绝该工具调用。"),
        PermissionDecision::Cancel => t("🛑 Cancelled.", "🛑 已取消。"),
    }
}

#[cfg(test)]
mod inbound_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_by_paragraphs_packs_paragraphs_within_limit() {
        let text = "第一段内容\n\n第二段内容\n\n第三段内容";
        let chunks = split_by_paragraphs(text, 12);
        assert_eq!(chunks, vec!["第一段内容\n\n第二段内容", "第三段内容"]);
    }

    #[test]
    fn split_by_paragraphs_splits_oversized_paragraph_by_lines() {
        let text = "line1\nline2\nline3\n\nshort";
        let chunks = split_by_paragraphs(text, 11);
        assert_eq!(chunks, vec!["line1\nline2", "line3", "short"]);
    }

    #[test]
    fn split_by_paragraphs_splits_oversized_line_by_chars() {
        let text = "一二三四五六七八九十";
        let chunks = split_by_paragraphs(text, 4);
        assert_eq!(chunks, vec!["一二三四", "五六七八", "九十"]);
    }

    #[test]
    fn split_by_paragraphs_returns_original_when_within_limit() {
        let text = "hello\n\nworld";
        assert_eq!(split_by_paragraphs(text, 100), vec![text]);
    }

    #[tokio::test]
    async fn concurrent_messages_on_same_session_queue_without_overlap() {
        use crate::agent_port::{
            ModelCatalog, ModelSelection, QuestionAnswer, SessionSummary, WorkspaceInfo,
        };
        use crate::channel::{
            AuthState, ChannelCapabilities, DeliveryReceipt,
        };
        use async_trait::async_trait;
        use futures::stream::BoxStream;
        use std::path::Path;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct SerialCheckAgent {
            in_flight: Arc<AtomicUsize>,
            max_concurrent: AtomicUsize,
            prompts_seen: Mutex<Vec<String>>,
        }

        #[async_trait]
        impl AgentPort for SerialCheckAgent {
            async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> { Ok(vec![]) }
            async fn list_sessions(&self, _: Option<&Path>) -> ImResult<Vec<SessionSummary>> { Ok(vec![]) }
            async fn create_session(&self, title: Option<&str>, ws: Option<&Path>) -> ImResult<SessionSummary> {
                Ok(SessionSummary {
                    session_id: "sess-serial".into(),
                    title: title.unwrap_or("IM Session").into(),
                    workspace_path: ws.map(|p| p.to_path_buf()),
                    updated_at: Utc::now(),
                    archived: false,
                })
            }
            async fn session_exists(&self, id: &str) -> ImResult<bool> { Ok(id == "sess-serial") }
            async fn list_models(&self, _: Option<&str>) -> ImResult<ModelCatalog> { Ok(ModelCatalog::default()) }
            async fn select_model(&self, _: &str, sel: ModelSelection) -> ImResult<ModelSelection> { Ok(sel) }
            async fn prompt(&self, _: &str, input: PromptInput) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
                let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                self.max_concurrent.fetch_max(now, Ordering::SeqCst);
                if now > 1 {
                    self.in_flight.fetch_sub(1, Ordering::SeqCst);
                    return Err(ImError::Other(anyhow::anyhow!(
                        "Session is already executing in another owner"
                    )));
                }
                self.prompts_seen.lock().await.push(input.text.clone());
                let text = input.text;
                let in_flight = self.in_flight.clone();
                let stream = futures::stream::once(async move {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    let reply = format!("ok:{text}");
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    AgentTurnEvent::TurnCompleted { full_text: reply, stop_reason: None }
                });
                Ok(Box::pin(stream))
            }
            async fn cancel(&self, _: &str) -> ImResult<()> { Ok(()) }
            async fn compact(&self, _: &str) -> ImResult<String> { Ok("ok".into()) }
            async fn respond_permission(&self, _: &str, _: &str, _: PermissionDecision) -> ImResult<()> { Ok(()) }
            async fn respond_question(&self, _: &str, _: &str, _: QuestionAnswer) -> ImResult<()> { Ok(()) }
        }

        struct FakeChannel {
            sent: Mutex<Vec<OutboundMessage>>,
        }

        #[async_trait]
        impl ImChannel for FakeChannel {
            fn id(&self) -> &'static str { "wechat" }
            fn display_name(&self) -> &'static str { "WeChat" }
            fn capabilities(&self) -> ChannelCapabilities {
                ChannelCapabilities {
                    supports_media_send: true,
                    max_text_chars: 100,
                    ..Default::default()
                }
            }
            async fn status(&self) -> ChannelStatus {
                ChannelStatus {
                    channel_id: "wechat".into(),
                    display_name: "WeChat".into(),
                    connected: true,
                    state: AuthState::Connected { account_id: "acc".into(), display_name: None },
                    capabilities: self.capabilities(),
                    active_account_id: Some("acc".into()),
                }
            }
            async fn start(&self, _: mpsc::Sender<InboundEvent>, _: CancellationToken) -> ImResult<()> { Ok(()) }
            async fn start_login(&self) -> ImResult<LoginSession> { Err(ImError::Protocol("unused".into())) }
            async fn disconnect(&self) -> ImResult<()> { Ok(()) }
            async fn send(&self, _: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
                let mut sent = self.sent.lock().await;
                let id = format!("m-{}", sent.len() + 1);
                sent.push(msg);
                Ok(DeliveryReceipt { message_id: id, sent_at: Utc::now() })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(SerialCheckAgent {
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_concurrent: AtomicUsize::new(0),
            prompts_seen: Mutex::new(Vec::new()),
        });
        let hub = ImHub::new(agent.clone(), state, dir.path().join("media"));
        let ch = Arc::new(FakeChannel { sent: Mutex::new(Vec::new()) });
        hub.register_channel(ch.clone()).await;

        let target = ChatTarget {
            channel_id: "wechat".into(),
            account_id: "acc".into(),
            chat_id: "user1".into(),
            thread_id: None,
        };
        let make_msg = |id: &str, text: &str| InboundEvent::Message(InboundMessage {
            message_id: id.into(),
            target: target.clone(),
            sender_id: "user1".into(),
            sender_name: None,
            is_group: false,
            mentioned_bot: false,
            text: text.into(),
            attachments: vec![],
            quote_message_id: None,
            quote_text: None,
            timestamp: Utc::now(),
        });

        hub.inject_event(make_msg("id-1", "first")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        hub.inject_event(make_msg("id-2", "second")).await.unwrap();
        // Two notices and two answers; a busy computer may take longer.
        for _ in 0..1000 {
            if ch.sent.lock().await.len() >= 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        assert_eq!(agent.max_concurrent.load(Ordering::SeqCst), 1);
        assert_eq!(*agent.prompts_seen.lock().await, vec!["first", "second"]);
        let texts: Vec<String> = ch.sent.lock().await.iter().map(|m| m.text.clone()).collect();
        assert!(texts.iter().any(|t| t.contains("ok:first")), "{texts:?}");
        assert!(texts.iter().any(|t| t.contains("ok:second")), "{texts:?}");
        assert!(!texts.iter().any(|t| t.contains("another owner")), "{texts:?}");

        // Each question is acknowledged before its answer, the waiting one as queued.
        let at = |part: &str| texts.iter().position(|t| t.contains(part)).unwrap();
        assert!(WORKING_ACKS.iter().any(|(_, zh)| *zh == texts[0]), "{texts:?}");
        assert!(at("已排队") < at("ok:first"), "{texts:?}");
        assert_eq!(texts.len(), 4, "{texts:?}");

        // Commands answer directly.
        hub.inject_event(make_msg("id-3", "/help")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(ch.sent.lock().await.len(), 5);
    }

    /// A background task that ends after its turn is reported, and its result
    /// gets a turn of its own. Nothing is taken while a turn runs.
    #[tokio::test]
    async fn finished_background_work_is_reported_and_continued() {
        use crate::agent_port::{
            ModelCatalog, ModelSelection, QuestionAnswer, SessionSummary, WorkspaceInfo,
        };
        use crate::channel::{AuthState, ChannelCapabilities, DeliveryReceipt};
        use async_trait::async_trait;
        use futures::stream::BoxStream;
        use std::path::Path;

        #[derive(Default)]
        struct Agent {
            work: Mutex<Vec<BackgroundWork>>,
            prompts: Mutex<Vec<(PromptMode, Option<PathBuf>)>>,
        }

        #[async_trait]
        impl AgentPort for Agent {
            async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> { Ok(vec![]) }
            async fn list_sessions(&self, _: Option<&Path>) -> ImResult<Vec<SessionSummary>> { Ok(vec![]) }
            async fn create_session(&self, _: Option<&str>, _: Option<&Path>) -> ImResult<SessionSummary> {
                Err(ImError::Protocol("unused".into()))
            }
            async fn session_exists(&self, _: &str) -> ImResult<bool> { Ok(true) }
            async fn list_models(&self, _: Option<&str>) -> ImResult<ModelCatalog> { Ok(ModelCatalog::default()) }
            async fn select_model(&self, _: &str, sel: ModelSelection) -> ImResult<ModelSelection> { Ok(sel) }
            async fn background_work(&self, _: &str) -> ImResult<BackgroundWork> {
                Ok(self.work.lock().await.pop().unwrap_or_default())
            }
            async fn prompt(&self, _: &str, input: PromptInput) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
                self.prompts.lock().await.push((input.mode, input.workspace_path));
                Ok(Box::pin(futures::stream::iter([AgentTurnEvent::TurnCompleted {
                    full_text: "the build passed".into(),
                    stop_reason: None,
                }])))
            }
            async fn cancel(&self, _: &str) -> ImResult<()> { Ok(()) }
            async fn compact(&self, _: &str) -> ImResult<String> { Ok("ok".into()) }
            async fn respond_permission(&self, _: &str, _: &str, _: PermissionDecision) -> ImResult<()> { Ok(()) }
            async fn respond_question(&self, _: &str, _: &str, _: QuestionAnswer) -> ImResult<()> { Ok(()) }
        }

        #[derive(Default)]
        struct Channel {
            sent: Mutex<Vec<OutboundMessage>>,
            closed: std::sync::atomic::AtomicBool,
        }

        #[async_trait]
        impl ImChannel for Channel {
            fn id(&self) -> &'static str { "wechat" }
            fn display_name(&self) -> &'static str { "WeChat" }
            fn capabilities(&self) -> ChannelCapabilities {
                ChannelCapabilities { max_text_chars: 100, ..Default::default() }
            }
            async fn status(&self) -> ChannelStatus {
                ChannelStatus {
                    channel_id: "wechat".into(),
                    display_name: "WeChat".into(),
                    connected: true,
                    state: AuthState::Connected { account_id: "acc".into(), display_name: None },
                    capabilities: self.capabilities(),
                    active_account_id: Some("acc".into()),
                }
            }
            async fn start(&self, _: mpsc::Sender<InboundEvent>, _: CancellationToken) -> ImResult<()> { Ok(()) }
            async fn start_login(&self) -> ImResult<LoginSession> { Err(ImError::Protocol("unused".into())) }
            async fn disconnect(&self) -> ImResult<()> { Ok(()) }
            async fn send(&self, _: &ChatTarget, msg: OutboundMessage) -> ImResult<DeliveryReceipt> {
                if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(ImError::ReplyWindowClosed("closed".into()));
                }
                self.sent.lock().await.push(msg);
                Ok(DeliveryReceipt { message_id: "m".into(), sent_at: Utc::now() })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(ImStateStore::open(dir.path().join("state.json")).unwrap());
        let agent = Arc::new(Agent::default());
        let hub = ImHub::new(agent.clone(), state.clone(), dir.path().join("media"));
        let channel = Arc::new(Channel::default());
        hub.register_channel(channel.clone()).await;
        let watch = Watched {
            target: ChatTarget {
                channel_id: "wechat".into(),
                account_id: "acc".into(),
                chat_id: "user1".into(),
                thread_id: None,
            },
            workspace_path: Some("/work".into()),
            origin: None,
            since: Instant::now(),
        };
        hub.watched.lock().await.insert("s1".into(), watch.clone());
        let work = |waiting| BackgroundWork { notices: vec!["● build completed".into()], waiting };
        let settle = || tokio::time::sleep(Duration::from_millis(100));

        // A running turn holds the session.
        let lock = hub.session_lock("s1").await;
        let running = lock.lock().await;
        agent.work.lock().await.push(work(true));
        hub.report_background_work(true).await;
        assert_eq!(agent.work.lock().await.len(), 1);
        drop(running);

        hub.report_background_work(true).await;
        settle().await;
        let texts: Vec<_> = channel.sent.lock().await.iter().map(|m| m.text.clone()).collect();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert!(texts[0].contains("build completed") && texts[1].contains("the build passed"), "{texts:?}");
        assert!(channel.sent.lock().await.iter().all(|message| message.proactive));
        assert_eq!(*agent.prompts.lock().await, [(PromptMode::Waiting, Some(PathBuf::from("/work")))]);
        assert!(hub.watched.lock().await.contains_key("s1"), "watched again after its turn");

        // Stopped work is only reported; nothing asks the model.
        agent.work.lock().await.push(work(false));
        hub.report_background_work(true).await;
        settle().await;
        assert_eq!(agent.prompts.lock().await.len(), 1);
        assert_eq!(channel.sent.lock().await.len(), 3);

        // An answer nobody can receive now waits for the user's next message.
        channel.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        agent.work.lock().await.push(work(true));
        hub.report_background_work(true).await;
        settle().await;
        let pending = state.read(|s| s.pending_notifications.iter().map(|n| n.text.clone()).collect::<Vec<_>>()).await;
        assert!(pending.iter().any(|text| text.contains("the build passed")), "{pending:?}");
    }
}
