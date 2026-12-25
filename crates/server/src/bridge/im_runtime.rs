//! In-process `NativeAgentPort` and singleton `ImRuntime` for `dcd` & `dc-server`.
//!
//! Bridges `deepseek-code-im::hub::ImHub` directly to `NativeEngine` + `Stores`
//! without any extra sidecar process or intermediate RPC protocol.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use deepseek_code_core::config::ConfigManager;
use deepseek_code_core::db::conversation_repo::WorkspaceMode;
use deepseek_code_core::db::session_store::{Projects, Stores};
use deepseek_code_core::native_engine::engine_core::ChatRequest;
use deepseek_code_core::native_engine::NativeEngine;
use deepseek_code_core::services::{chat_commands, chat_turns};
use deepseek_code_im::agent_port::{
    AgentPort, AgentTurnEvent, BackgroundWork, ModelCatalog, ModelInfo, ModelSelection, PermissionDecision,
    PermissionModeView, PromptInput, PromptMode, QuestionAnswer, SessionSummary, WorkspaceInfo,
};
use deepseek_code_im::channel::{AuthState, LoginSession};
use deepseek_code_im::channels::dingtalk::DingTalkChannel;
use deepseek_code_im::channels::feishu::FeishuChannel;
use deepseek_code_im::channels::qq::QqChannel;
use deepseek_code_im::channels::slack::SlackChannel;
use deepseek_code_im::channels::telegram::TelegramChannel;
use deepseek_code_im::channels::wechat::WeChatChannel;
use deepseek_code_im::hub::ImHub;
use deepseek_code_im::ownership::Host;
use deepseek_code_im::state::ImStateStore;
use deepseek_code_im::{ImError, ImResult};
use futures::stream::BoxStream;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

/// In-process `AgentPort` backed directly by `NativeEngine` + `Stores`.
pub struct NativeAgentPort {
    db: Arc<Stores>,
    engine: Arc<Mutex<Option<NativeEngine>>>,
    config: Arc<Mutex<Option<ConfigManager>>>,
    /// Tracks `request_id -> tool_use_id` for pending permission/question callbacks.
    pending_tools: Arc<Mutex<HashMap<String, String>>>,
    /// Per-session selected model overrides (`session_id -> ModelSelection`).
    session_models: Arc<Mutex<HashMap<String, ModelSelection>>>,
}

impl NativeAgentPort {
    pub fn new(
        db: Arc<Stores>,
        engine: Arc<Mutex<Option<NativeEngine>>>,
        config: Arc<Mutex<Option<ConfigManager>>>,
    ) -> Self {
        Self {
            db,
            engine,
            config,
            pending_tools: Arc::new(Mutex::new(HashMap::new())),
            session_models: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    async fn resolve_model_selection(&self, session_id: &str) -> ImResult<ModelSelection> {
        if let Some(sel) = self.session_models.lock().await.get(session_id).cloned() {
            return Ok(sel);
        }
        if let Some(cm) = self.config.lock().await.as_mut() {
            let cfg = cm.model_catalog().map_err(ImError::Other)?;
            let selected = cfg.model.as_deref().and_then(|m| m.split_once("::"));
            let id = selected
                .map(|(p, _)| p)
                .or(cfg.default_provider_id.as_deref());
            let preferred = cfg
                .providers
                .iter()
                .filter(|p| p.enabled)
                .find(|p| id.map_or(p.is_default, |id| id == p.id))
                .or_else(|| cfg.providers.iter().find(|p| p.enabled));
            if let Some(p) = preferred {
                if let Some(m) = p
                    .models
                    .iter()
                    .find(|m| m.enabled && selected.is_none_or(|(_, id)| m.id == id))
                {
                    return Ok(ModelSelection {
                        provider_id: Some(p.id.clone()),
                        model_id: m.id.clone(),
                        reasoning_effort: cfg.effort,
                    });
                }
            }
        }
        Ok(ModelSelection {
            provider_id: None,
            model_id: "deepseek-chat".to_string(),
            reasoning_effort: None,
        })
    }

    async fn with_engine<T>(&self, read: impl FnOnce(&NativeEngine) -> T) -> ImResult<T> {
        let engine = self.engine.lock().await;
        let engine = engine.as_ref().ok_or_else(|| ImError::Protocol("The engine is not ready".into()))?;
        Ok(read(engine))
    }

    async fn sync_providers(&self) -> ImResult<()> {
        let providers = self
            .config
            .lock()
            .await
            .as_mut()
            .map(ConfigManager::runtime_providers)
            .transpose()
            .map_err(ImError::Other)?;
        if let Some(providers) = providers {
            if let Some(engine) = self.engine.lock().await.as_ref() {
                engine.sync_providers(providers).await;
            }
        }
        Ok(())
    }
}

#[async_trait]
impl AgentPort for NativeAgentPort {
    async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>> {
        let db = self.db.clone();
        let projects = tokio::task::spawn_blocking(move || db.projects())
            .await
            .map_err(|e| ImError::Other(e.into()))?
            .map_err(ImError::Other)?;
        Ok(projects
            .into_iter()
            .filter_map(|p| {
                let ws = p.workspace_path.filter(|s| !s.is_empty())?;
                Some(WorkspaceInfo {
                    id: p.id,
                    path: PathBuf::from(ws),
                    title: p.name,
                })
            })
            .collect())
    }

    async fn list_sessions(&self, workspace: Option<&Path>) -> ImResult<Vec<SessionSummary>> {
        let db = self.db.clone();
        let ws_filter = workspace.map(|p| p.to_path_buf());
        let rows = tokio::task::spawn_blocking(move || db.conversations())
            .await
            .map_err(|e| ImError::Other(e.into()))?
            .map_err(ImError::Other)?;

        let mut list = Vec::new();
        for row in rows {
            let ws_path = row
                .workspace_path
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            if let Some(ref filter) = ws_filter {
                if ws_path.as_deref() != Some(filter.as_path()) {
                    continue;
                }
            }
            let updated_at = DateTime::parse_from_rfc3339(&row.updated_at)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            list.push(SessionSummary {
                session_id: row.id,
                title: row.title.unwrap_or_else(|| "IM 会话".to_string()),
                workspace_path: ws_path,
                updated_at,
                archived: false,
            });
        }
        Ok(list)
    }

    async fn create_session(
        &self,
        title: Option<&str>,
        workspace: Option<&Path>,
    ) -> ImResult<SessionSummary> {
        let id = uuid::Uuid::new_v4().to_string();
        let title_str = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("IM 会话")
            .to_string();
        let ModelSelection {
            provider_id,
            model_id,
            ..
        } = self.resolve_model_selection(&id).await?;
        let model_key = match provider_id {
            Some(p) if !p.is_empty() => Some(format!("{p}::{model_id}")),
            _ => Some(model_id),
        };
        let db = self.db.clone();
        let id_c = id.clone();
        let title_c = title_str.clone();
        let ws_c = workspace.map(|p| p.to_path_buf());
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            use deepseek_code_core::db::session_store::{CreateOptions, ProjectSelection};
            db.create(
                &id_c,
                CreateOptions {
                    title: Some(title_c),
                    research: false,
                    workspace_mode: Some(WorkspaceMode::Code.as_str().into()),
                    project: ws_c.map(ProjectSelection::Workspace),
                    ..CreateOptions::from_desktop_model(model_key.as_deref())?
                },
            )?;
            Ok(())
        })
        .await
        .map_err(|e| ImError::Other(e.into()))?
        .map_err(ImError::Other)?;

        Ok(SessionSummary {
            session_id: id,
            title: title_str,
            workspace_path: workspace.map(|p| p.to_path_buf()),
            updated_at: Utc::now(),
            archived: false,
        })
    }

    async fn session_exists(&self, session_id: &str) -> ImResult<bool> {
        let db = self.db.clone();
        let sid = session_id.to_string();
        let exists = tokio::task::spawn_blocking(move || db.conversation_metadata(&sid))
            .await
            .map_err(|e| ImError::Other(e.into()))?
            .map_err(ImError::Other)?
            .is_some();
        Ok(exists)
    }

    async fn list_models(&self, session_id: Option<&str>) -> ImResult<ModelCatalog> {
        let mut models = Vec::new();
        if let Some(cm) = self.config.lock().await.as_mut() {
            let cfg = cm.model_catalog().map_err(ImError::Other)?;
            for p in &cfg.providers {
                if !p.enabled {
                    continue;
                }
                for m in &p.models {
                    if !m.enabled {
                        continue;
                    }
                    models.push(ModelInfo {
                        provider_id: p.id.clone(),
                        model_id: m.id.clone(),
                        display_name: format!("{}:{}", p.name, m.name),
                        supports_reasoning: false,
                        effort: None,
                    });
                }
            }
        }
        let current = match session_id {
            Some(sid) => Some(self.resolve_model_selection(sid).await?),
            None => None,
        };
        Ok(ModelCatalog { current, models })
    }

    async fn select_model(
        &self,
        session_id: &str,
        selection: ModelSelection,
    ) -> ImResult<ModelSelection> {
        self.session_models
            .lock()
            .await
            .insert(session_id.to_string(), selection.clone());
        Ok(selection)
    }

    async fn prompt(
        &self,
        session_id: &str,
        input: PromptInput,
    ) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
        let selection = self.resolve_model_selection(session_id).await?;
        self.sync_providers().await?;
        let provider_id = selection.provider_id;
        let model = selection.model_id;
        let effort = selection.reasoning_effort;

        // Compose user text including quote & attachment paths for the agent.
        let mut content = String::new();
        if let Some(ref q) = input.quote_text {
            content.push_str(&format!("> 引用：{q}\n\n"));
        }
        if !input.text.trim().is_empty() {
            content.push_str(input.text.trim());
        }
        if !input.attachments.is_empty() {
            if !content.is_empty() {
                content.push_str("\n\n");
            }
            content.push_str("[用户发送的附件]\n");
            for att in &input.attachments {
                content.push_str(&format!(
                    "- {} ({:?}): {}\n",
                    att.filename,
                    att.kind,
                    att.path.display()
                ));
            }
        }

        let api_format = {
            let guard = self.engine.lock().await;
            match guard.as_ref() {
                Some(eng) => eng
                    .resolve_provider(&model)
                    .await
                    .map(|p| p.provider.api_format)
                    .unwrap_or(deepseek_code_core::native_engine::provider_manager::ApiFormat::OpenAI),
                None => deepseek_code_core::native_engine::provider_manager::ApiFormat::OpenAI,
            }
        };
        let db_admit = self.db.clone();
        let sid_admit = session_id.to_string();
        let typed = (input.mode != PromptMode::Waiting).then(|| content.clone());
        let turn = tokio::task::spawn_blocking(move || {
            chat_turns::admit(&db_admit, &sid_admit, typed.as_deref(), &api_format)
        })
        .await
        .map_err(|e| ImError::Other(e.into()))?
        .map_err(ImError::Other)?;
        let Some(mut turn) = turn else {
            return Ok(Box::pin(futures::stream::empty()));
        };

        let mut messages = std::mem::take(&mut turn.messages);
        if messages.is_empty() {
            messages.push(serde_json::json!({
                "role": "user",
                "content": content,
            }));
        }

        let session_origin = Some(match input.origin {
            Some(origin) => deepseek_code_core::prompt::SessionOrigin {
                surface: "im".to_string(),
                channel: Some(origin.channel_id),
                chat_type: Some(if origin.is_group { "group" } else { "direct" }.to_string()),
                account_id: (!origin.account_id.is_empty()).then_some(origin.account_id),
                sender_id: (!origin.sender_id.is_empty()).then_some(origin.sender_id),
                sender_name: origin.sender_name,
            },
            None => deepseek_code_core::prompt::SessionOrigin {
                surface: "im".to_string(),
                ..Default::default()
            },
        });

        let chat_req = ChatRequest {
            max_requests: None,
            response_schema: None,
            provider_id,
            effort,
            conversation_id: session_id.to_string(),
            context_boundary: turn.context_boundary.clone(),
            assistant_message_id: Some(turn.assistant_id.clone()),
            messages,
            model,
            system_prompt: None,
            standalone_frontend: false,
            max_tokens: None,
            workspace_path: input
                .workspace_path
                .map(|p| p.to_string_lossy().to_string()),
            temperature: None,
            top_p: None,
            reasoning_mode: None,
            session_origin,
        };

        let engine_rx = {
            let guard = self.engine.lock().await;
            let engine = guard
                .as_ref()
                .ok_or_else(|| ImError::Protocol("NativeEngine 尚未初始化，请先在设置中配置模型".into()))?;
            engine
                .send_message_with_lease(chat_req, false, turn.lease.clone())
                .await
                .map_err(ImError::Other)?
        };

        Ok(chat_turns::stream(
            self.db.clone(),
            session_id.to_string(),
            turn,
            engine_rx,
            self.pending_tools.clone(),
            false,
        ))
    }

    async fn background_work(&self, session_id: &str) -> ImResult<BackgroundWork> {
        let (db, session) = (self.db.clone(), session_id.to_string());
        tokio::task::spawn_blocking(move || chat_turns::collect_background(&db, &session))
            .await
            .map_err(|e| ImError::Other(e.into()))?
            .map_err(ImError::Other)
    }

    async fn cancel(&self, session_id: &str) -> ImResult<()> {
        if let Some(engine) = self.engine.lock().await.as_ref() {
            engine.cancel_turn(session_id).await;
        }
        Ok(())
    }

    async fn compact(&self, session_id: &str) -> ImResult<String> {
        let selection = self.resolve_model_selection(session_id).await?;
        self.sync_providers().await?;
        // The engine is not Clone; hold the guard like send_message does.
        let guard = self.engine.lock().await;
        let engine = guard.as_ref().ok_or_else(|| {
            ImError::Protocol("NativeEngine 尚未初始化，请先在设置中配置模型".into())
        })?;
        let model = selection.model_id;
        let provider_id = match selection.provider_id.filter(|s| !s.trim().is_empty()) {
            Some(id) => id,
            None => engine
                .resolve_provider(&model)
                .await
                .map(|r| r.provider.id)
                .ok_or_else(|| ImError::Protocol(format!("Cannot resolve provider for model `{model}`")))?,
        };
        let db_lease = self.db.clone();
        let sid_lease = session_id.to_string();
        let _lease = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let shard = db_lease.open_session(&sid_lease)?;
            shard.acquire_execution()
        })
        .await
        .map_err(|e| ImError::Other(e.into()))?
        .map_err(ImError::Other)?;

        let result = deepseek_code_core::services::compaction::compact(
            engine,
            self.db.as_ref(),
            session_id,
            &provider_id,
            &model,
            "",
        )
        .await
        .map_err(ImError::Other)?;

        let mut summary = format!("{} messages summarized", result.summarized_messages);
        if let (Some(before), Some(after)) = (result.context_tokens_before, result.context_tokens_after) {
            summary.push_str(&format!(" (~{before} -> ~{after} tokens)"));
        }
        Ok(summary)
    }

    async fn permission_mode(
        &self,
        session_id: &str,
        change: Option<&str>,
    ) -> ImResult<PermissionModeView> {
        let host = self.with_engine(|engine| engine.permission_manager().clone()).await?;
        let (db, id) = (self.db.clone(), session_id.to_string());
        let change = change.map(str::to_owned);
        let (mode, bypass_available) = tokio::task::spawn_blocking(move || {
            chat_commands::permission_mode(db.as_ref(), &host, &id, change.as_deref())
        })
        .await
        .map_err(|e| ImError::Other(e.into()))?
        .map_err(ImError::Other)?;
        Ok(PermissionModeView { mode: mode.into(), bypass_available })
    }

    async fn settings_command(
        &self,
        workspace: Option<&Path>,
        command: &str,
        arg: &str,
    ) -> ImResult<String> {
        let mcp = self.with_engine(NativeEngine::mcp_manager).await?;
        chat_commands::run(self.db.data_dir(), workspace, mcp.as_deref(), command, arg)
            .await
            .map_err(ImError::Other)
    }

    async fn respond_permission(
        &self,
        session_id: &str,
        request_id: &str,
        decision: PermissionDecision,
    ) -> ImResult<()> {
        let tool_use_id = self
            .pending_tools
            .lock()
            .await
            .remove(request_id)
            .unwrap_or_default();
        let behavior = match decision {
            PermissionDecision::AllowOnce | PermissionDecision::AllowSession => "allow",
            PermissionDecision::Deny | PermissionDecision::Cancel => "deny",
        };
        let guard = self.engine.lock().await;
        let engine = guard
            .as_ref()
            .ok_or_else(|| ImError::Protocol("NativeEngine unavailable".into()))?;
        engine
            .resume_scoped_answer(session_id, request_id, &tool_use_id, behavior.to_string(), true)
            .await
            .map_err(ImError::Other)?;
        Ok(())
    }

    async fn respond_question(
        &self,
        session_id: &str,
        request_id: &str,
        answer: QuestionAnswer,
    ) -> ImResult<()> {
        let tool_use_id = self
            .pending_tools
            .lock()
            .await
            .remove(request_id)
            .unwrap_or_default();
        let answer_text = answer
            .custom_text
            .unwrap_or_else(|| answer.selected.join(", "));
        let guard = self.engine.lock().await;
        let engine = guard
            .as_ref()
            .ok_or_else(|| ImError::Protocol("NativeEngine unavailable".into()))?;
        engine
            .resume_scoped_answer(session_id, request_id, &tool_use_id, answer_text, false)
            .await
            .map_err(ImError::Other)?;
        Ok(())
    }
}

/// Active QR login handle polled by the Desktop settings UI over HTTP.
pub struct ActiveQrLogin {
    pub session_id: String,
    pub latest_state: Arc<RwLock<AuthState>>,
    pub verify_tx: Option<mpsc::Sender<String>>,
    pub cancel: CancellationToken,
}

/// Singleton IM runtime shared across `AppState` (both Desktop `dcd` and `dc-server`).
pub struct ImRuntime {
    pub hub: Arc<ImHub>,
    /// Decides whether this process runs the channels.
    pub host: Arc<Host>,
    active_logins: Mutex<HashMap<String, ActiveQrLogin>>,
}

impl ImRuntime {
    /// Initialize the singleton `ImRuntime`, register all built-in channels (WeChat iLink),
    /// and run the channels with saved credentials unless another program does.
    pub fn initialize(
        data_dir: &Path,
        db: Arc<Stores>,
        engine: Arc<Mutex<Option<NativeEngine>>>,
        config: Arc<Mutex<Option<ConfigManager>>>,
    ) -> Arc<Self> {
        let im_dir = deepseek_code_core::data_layout::DataLayout::from_root(data_dir)
            .state_root()
            .join("im");
        let legacy_state = data_dir.join("im").join("state.json");
        let state_path = im_dir.join("state.json");
        if legacy_state.exists() && !state_path.exists() {
            let _ = std::fs::create_dir_all(&im_dir);
            let _ = std::fs::rename(&legacy_state, &state_path);
        }
        let media_dir = im_dir.join("media");

        let state_store = Arc::new(
            ImStateStore::open(&state_path).unwrap_or_else(|e| {
                tracing::error!(module = "IM_Runtime", "Failed to open IM state store: {e}; using fallback");
                let fallback = std::env::temp_dir().join("deepseek-code-im-fallback.json");
                ImStateStore::open(fallback).expect("fallback IM state store")
            }),
        );

        let agent: Arc<dyn AgentPort> = Arc::new(NativeAgentPort::new(db, engine, config));
        deepseek_code_im::i18n::set_language_source(deepseek_code_core::config::ui_language::is_chinese);
        let hub = ImHub::new(agent, state_store.clone(), media_dir.clone());

        let program = std::env::current_exe().ok()
            .and_then(|path| path.file_stem().map(|name| name.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "DeepSeek Code".into());
        let host = Arc::new(Host::new(hub.clone(), im_dir, program));
        let runtime = Arc::new(Self {
            hub: hub.clone(),
            host: host.clone(),
            active_logins: Mutex::new(HashMap::new()),
        });

        // Register built-in channels, then run them while no other program does.
        let hub_init = hub.clone();
        let state_init = state_store.clone();
        tokio::spawn(async move {
            if let Ok(wechat) = WeChatChannel::new(state_init.clone(), media_dir) {
                hub_init.register_channel(Arc::new(wechat)).await;
            }
            if let Ok(feishu) = FeishuChannel::feishu(state_init.clone()) {
                hub_init.register_channel(Arc::new(feishu.with_long_connection())).await;
            }
            if let Ok(lark) = FeishuChannel::lark(state_init.clone()) {
                hub_init.register_channel(Arc::new(lark.with_long_connection())).await;
            }
            if let Ok(dingtalk) = DingTalkChannel::new(state_init.clone()) {
                hub_init.register_channel(Arc::new(dingtalk)).await;
            }
            if let Ok(telegram) = TelegramChannel::new(state_init.clone()) {
                hub_init.register_channel(Arc::new(telegram)).await;
            }
            if let Ok(slack) = SlackChannel::new(state_init.clone()) {
                hub_init.register_channel(Arc::new(slack)).await;
            }
            if let Ok(qq) = QqChannel::new(state_init.clone()) {
                hub_init.register_channel(Arc::new(qq)).await;
            }
            host.run().await;
        });

        runtime
    }

    /// Start (or restart) a QR login session for `channel_id` and return `(session_id, initial_state)`.
    pub async fn start_qr_login(&self, channel_id: &str) -> ImResult<(String, AuthState)> {
        // Cancel any previous login session for this channel.
        if let Some(prev) = self.active_logins.lock().await.remove(channel_id) {
            prev.cancel.cancel();
        }

        let LoginSession {
            session_id,
            mut events,
            verify_tx,
            cancel,
        } = self.hub.start_login(channel_id).await?;

        let latest = Arc::new(RwLock::new(AuthState::Connecting));
        // Wait briefly for the first `QrReady` or `Error` event so the UI gets the QR immediately.
        if let Ok(Some(first)) =
            tokio::time::timeout(std::time::Duration::from_secs(12), events.recv()).await
        {
            *latest.write().await = first;
        }

        let initial_state = latest.read().await.clone();
        let latest_bg = latest.clone();
        let host_bg = self.host.clone();
        let ch_id = channel_id.to_string();

        tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                let connected = matches!(ev, AuthState::Connected { .. });
                *latest_bg.write().await = ev;
                if connected {
                    // The program that has the accounts picks the new one up by itself.
                    if let Err(e) = host_bg.start_channel(&ch_id).await {
                        tracing::info!(module = "IM_Runtime", channel = %ch_id, "Not started here after login: {e}");
                    }
                    break;
                }
            }
        });

        self.active_logins.lock().await.insert(
            channel_id.to_string(),
            ActiveQrLogin {
                session_id: session_id.clone(),
                latest_state: latest,
                verify_tx,
                cancel,
            },
        );

        Ok((session_id, initial_state))
    }

    pub async fn login_status(&self, channel_id: &str) -> Option<(String, AuthState)> {
        let guard = self.active_logins.lock().await;
        let active = guard.get(channel_id)?;
        let st = active.latest_state.read().await.clone();
        Some((active.session_id.clone(), st))
    }

    pub async fn submit_verify_code(&self, channel_id: &str, code: String) -> ImResult<()> {
        let tx = {
            let guard = self.active_logins.lock().await;
            guard
                .get(channel_id)
                .and_then(|a| a.verify_tx.clone())
                .ok_or_else(|| ImError::Protocol("no active login session awaiting verification code".into()))?
        };
        tx.send(code)
            .await
            .map_err(|_| ImError::Protocol("login session closed".into()))?;
        Ok(())
    }

    pub async fn cancel_login(&self, channel_id: &str) {
        if let Some(active) = self.active_logins.lock().await.remove(channel_id) {
            active.cancel.cancel();
        }
    }
}
