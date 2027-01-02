//! Abstract `AgentPort` trait decoupling `im-core` from any concrete agent host.
//!
//! - In Desktop (`dcd`) and headless server (`dc-server`), `NativeAgentPort`
//!   implements this directly over `NativeEngine` + `Stores` + `PermissionManager`.
//! - In CLI (`dcl`), a CLI adapter can implement this over `Session`.
//! - In tests, a lightweight `MockAgentPort` drives the entire `ImHub` end-to-end.

use crate::channel::{Attachment, ChatTarget};
use crate::ImResult;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Summary of an agent workspace / project.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub id: String,
    pub path: PathBuf,
    pub title: String,
}

/// Summary of an agent session / conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub title: String,
    pub workspace_path: Option<PathBuf>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub archived: bool,
}

/// Model option exposed to `/model`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub provider_id: String,
    pub model_id: String,
    pub display_name: String,
    #[serde(default)]
    pub supports_reasoning: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// Catalog of models and the currently selected model for a session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelCatalog {
    pub current: Option<ModelSelection>,
    pub models: Vec<ModelInfo>,
}

/// Selected model + optional reasoning effort.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSelection {
    pub provider_id: Option<String>,
    pub model_id: String,
    pub reasoning_effort: Option<String>,
}

/// How to submit a prompt when a turn is already running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptMode {
    #[default]
    Queue,
    Steer,
    /// Run what already waits in the session's queue, such as the result of a
    /// background task. The input's text is not used.
    Waiting,
}

/// Provenance of an inbound IM message passed to [`AgentPort::prompt`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PromptOrigin {
    pub channel_id: String,
    pub account_id: String,
    pub is_group: bool,
    pub sender_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_name: Option<String>,
}

/// Input submitted to [`AgentPort::prompt`].
#[derive(Debug, Clone)]
pub struct PromptInput {
    pub text: String,
    pub attachments: Vec<Attachment>,
    pub mode: PromptMode,
    pub workspace_path: Option<PathBuf>,
    pub quote_text: Option<String>,
    pub origin: Option<PromptOrigin>,
}

/// Decision sent back for a tool approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    AllowOnce,
    /// Allow this tool call and automatically approve all subsequent tool calls
    /// in the same session (strictly scoped to this `session_id`).
    AllowSession,
    Deny,
    Cancel,
    /// Nobody answered before the request expired.
    Expired,
}

/// Answer sent back for an `AskUserQuestion` request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestionAnswer {
    pub selected: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_text: Option<String>,
}

/// Question option presented to an IM user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

/// Request to restart the hosting IM daemon (supported only under `dcl im run`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImRestartRequest {
    pub target: ChatTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<PathBuf>,
    #[serde(default)]
    pub auto_continue: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The permission mode of a session, as `/permissions` shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionModeView {
    /// `ask`, `accept-edits`, `plan`, `auto`, `dont-ask` or `bypass`.
    pub mode: String,
    pub bypass_available: bool,
}

/// Background work of a session that finished since the last look.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackgroundWork {
    /// One line per finished task, for the chat.
    pub notices: Vec<String>,
    /// The results wait for the model: run a [`PromptMode::Waiting`] turn.
    pub waiting: bool,
}

fn unsupported() -> crate::ImError {
    crate::ImError::Other(anyhow::anyhow!(crate::i18n::t(
        "This host does not support the command",
        "当前程序不支持该指令",
    )))
}

/// Whether the current host supports restarting itself from an IM command/tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartSupport {
    /// Host accepted the restart request and will shut down and relaunch.
    Scheduled,
    /// Host is not a standalone `dcl im run` daemon (e.g. Desktop / server).
    Unsupported(String),
}

/// Events emitted by an active agent turn to [`crate::hub::ImHub`].
#[derive(Debug, Clone)]
pub enum AgentTurnEvent {
    TurnStarted {
        model: String,
    },
    /// Incremental assistant reply text (reasoning/thinking is kept separate).
    TextDelta(String),
    /// Incremental reasoning text (filtered out on channels that don't display it).
    ThinkingDelta(String),
    ToolStarted {
        tool_use_id: String,
        tool_name: String,
        display_title: Option<String>,
    },
    ToolFinished {
        tool_use_id: String,
        tool_name: String,
        is_error: bool,
    },
    ApprovalRequested {
        request_id: String,
        tool_use_id: String,
        tool_name: String,
        input: Value,
    },
    QuestionRequested {
        request_id: String,
        tool_use_id: String,
        question: String,
        options: Vec<QuestionOption>,
        multi_select: bool,
    },
    /// The model invoked the `Restart` tool during this turn.
    RestartRequested {
        auto_continue: bool,
        reason: Option<String>,
    },
    TurnCompleted {
        full_text: String,
        stop_reason: Option<String>,
    },
    TurnFailed {
        error: String,
    },
}

impl AgentTurnEvent {
    /// Both native hosts receive one normalized question per engine event.
    pub fn question_requested(
        request_id: String,
        tool_use_id: String,
        question: String,
        labels: Vec<String>,
        tool_input: &Value,
    ) -> Self {
        Self::QuestionRequested {
            request_id,
            tool_use_id,
            question,
            options: labels
                .into_iter()
                .map(|label| QuestionOption {
                    label,
                    description: String::new(),
                })
                .collect(),
            multi_select: tool_input["multiSelect"].as_bool().unwrap_or(false),
        }
    }
}

/// Only completed caller speech and played assistant speech are persisted.
/// This is deliberately not a PromptInput: no IM commands, approval fallback,
/// injected workspace context or globally enabled tools are safe on a phone.
#[derive(Clone)]
pub struct CallMessage {
    pub assistant: bool,
    pub text: String,
}

pub struct CallStart {
    pub line: String,
    pub peer: Option<String>,
    pub project: PathBuf,
    pub model: Option<String>,
    pub stamp: String,
    pub missed: bool,
}

/// Immutable for the lifetime of one leg, even when a busy call shares the shard.
#[derive(Default)]
pub struct CallSession {
    pub session_id: String,
    pub incarnation: String,
    pub stamp: String,
    pub previous: String,
    pub model: String,
    pub notes: Option<CallNotes>,
}

#[derive(Clone)]
pub struct CallNotes {
    pub initial: String,
    pub sender: tokio::sync::mpsc::Sender<NoteRequest>,
}

pub enum NoteRequest {
    Read(tokio::sync::oneshot::Sender<String>),
    Write(String),
}

pub struct CallRequest {
    pub system: String,
    pub history: Vec<CallMessage>,
    pub effort: Option<String>,
    /// Only present on shared lines. Never infer from the daemon cwd.
    pub shared_project: Option<PathBuf>,
    /// The line's project, whose own tool switches apply to its calls.
    pub project: PathBuf,
    /// Only for lines that opted in.
    pub web_search: bool,
}

/// What a spoken answer in a group call uses, taken from the call's session.
pub struct CallContext {
    pub session: CallSession,
    pub project: PathBuf,
    pub shared_project: Option<PathBuf>,
    pub web_search: bool,
}

/// Abstract agent backend interface consumed by [`crate::hub::ImHub`].
#[async_trait]
pub trait AgentPort: Send + Sync {
    async fn list_workspaces(&self) -> ImResult<Vec<WorkspaceInfo>>;

    async fn list_sessions(&self, workspace: Option<&Path>) -> ImResult<Vec<SessionSummary>>;

    async fn create_session(
        &self,
        title: Option<&str>,
        workspace: Option<&Path>,
    ) -> ImResult<SessionSummary>;

    async fn session_exists(&self, session_id: &str) -> ImResult<bool>;

    /// Resolve the host's storage key, never a path supplied by an IM sender.
    async fn call_directory(&self, _session_id: &str) -> ImResult<PathBuf> {
        Err(crate::ImError::Unsupported)
    }

    /// Select the session and load private phone context before answering.
    async fn create_call_session(&self, _start: CallStart) -> ImResult<CallSession> {
        Err(crate::ImError::Unsupported)
    }

    /// For [`AgentPort::call_turn`] in a call that belongs to an IM session.
    async fn call_context(
        &self,
        _session_id: &str,
        _workspace: Option<&Path>,
    ) -> ImResult<CallContext> {
        Err(crate::ImError::Unsupported)
    }

    /// Dropping the stream cancels generation. Never persist generated text here.
    async fn call_turn(
        &self,
        _call: &CallSession,
        _request: CallRequest,
    ) -> ImResult<BoxStream<'static, AgentTurnEvent>> {
        Err(crate::ImError::Unsupported)
    }

    async fn append_call_message(
        &self,
        _call: &CallSession,
        _message: CallMessage,
    ) -> ImResult<()> {
        Err(crate::ImError::Unsupported)
    }

    async fn call_ended(
        &self,
        _call: &CallSession,
        _reason: &str,
        _seconds: u64,
        _history: Vec<CallMessage>,
    ) -> ImResult<()> {
        Err(crate::ImError::Unsupported)
    }

    async fn list_models(&self, session_id: Option<&str>) -> ImResult<ModelCatalog>;

    async fn select_model(
        &self,
        session_id: &str,
        selection: ModelSelection,
    ) -> ImResult<ModelSelection>;

    async fn prompt(
        &self,
        session_id: &str,
        input: PromptInput,
    ) -> ImResult<BoxStream<'static, AgentTurnEvent>>;

    async fn cancel(&self, session_id: &str) -> ImResult<()>;

    async fn compact(&self, session_id: &str) -> ImResult<String>;

    async fn respond_permission(
        &self,
        session_id: &str,
        request_id: &str,
        decision: PermissionDecision,
    ) -> ImResult<()>;

    async fn respond_question(
        &self,
        session_id: &str,
        request_id: &str,
        answer: QuestionAnswer,
    ) -> ImResult<()>;

    /// Claims the background work of a session that finished while no turn ran.
    async fn background_work(&self, _session_id: &str) -> ImResult<BackgroundWork> {
        Ok(BackgroundWork::default())
    }

    /// The permission mode of one session; `change` sets it first. An unknown
    /// or refused mode is an error to show to the user.
    async fn permission_mode(
        &self,
        _session_id: &str,
        _change: Option<&str>,
    ) -> ImResult<PermissionModeView> {
        Err(unsupported())
    }

    /// Runs `/skills`, `/mcp`, `/tools` or `/mode` (`command` has no slash)
    /// and returns the reply.
    async fn settings_command(
        &self,
        _workspace: Option<&Path>,
        _command: &str,
        _arg: &str,
    ) -> ImResult<String> {
        Err(unsupported())
    }

    /// Request a host restart (only supported when running under `dcl im run`).
    async fn request_restart(&self, _req: ImRestartRequest) -> ImResult<RestartSupport> {
        Ok(RestartSupport::Unsupported(
            crate::i18n::t(
                "Restart is only supported when IM is started via `dcl im run`.",
                "仅通过 `dcl im run` 启动的 IM 服务支持 `/restart`。",
            )
            .to_string(),
        ))
    }
}
