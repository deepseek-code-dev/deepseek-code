mod answers;
mod background_transcript;
mod coordination;
mod events;
mod model_selection;
mod permission_modes;
mod saved_sessions;
mod startup;
mod timed_turn;
mod turn_loop;
mod turn_setup;
use answers::*;
use background_transcript::*;
use events::*;
pub(crate) use answers::{emit_json, is_memory_note, queues_mid_turn};
pub(crate) use events::{event_json, event_json_with};

mod mcp_owner;
pub(crate) use mcp_owner::WorkerMcp;
#[cfg(test)]
use crate::fixture_sql::FixtureSql;
use deepseek_code_core::db::session_store::{ExecutorHistory, SegmentPlacement, SegmentUpdate};
use crate::terminal::input::TerminalInput;
use crate::{
    args::{Cli, OutputFormat, PermissionModeArg},
    config::Selection,
};
use anyhow::{bail, Context, Result};
use deepseek_code_core::services::session_worker::{McpOp, McpResult, RequestLaunch};
use deepseek_code_core::{
    cache::FileCache,
    db::message_repo,
    mcp::{McpServerManager, McpToolRegistry},
    native_engine::{
        engine_core::ChatRequest, provider_manager::ProviderManager, tool_loop::EngineEvent,
        NativeEngine,
    },
    permissions::PermissionMode,
    runtime::{self, RuntimePaths, SessionStore},
    services::resource_monitor::{ResourceMonitor, ResourceMonitorConfig},
};
use serde_json::{json, Value};
use std::{
    io::{self, Write},
    sync::Arc,
};
use tokio::sync::Mutex;

/// One stdin reader for the entire REPL, also used for tool questions. A detached
/// OS thread avoids Tokio's uncancellable stdin read blocking runtime shutdown.
pub fn terminal_input() -> TerminalInput {
    TerminalInput::new()
}

/// A direct print/json owner that died cannot run its own `Drop` guard, so its
/// execution turn stays `running` forever. Settle it only after proving that no
/// process holds the execution lease, and never replay the request.
///
/// The lease is taken for the settlement itself only, so two resumed terminals
/// cannot settle concurrently; it is dropped before the caller displays
/// anything and is not observation.
fn settle_abandoned_turns(
    _paths: &RuntimePaths,
    store: &SessionStore,
    id: &str,
) -> Vec<deepseek_code_core::db::turn_repo::TurnRecord> {
    let Ok(history)=store.db.executor_history(id) else {return Vec::new()};
    let Ok(Some(lease))=history.execution_lease() else {return Vec::new()};
    history.settle_abandoned(&lease).unwrap_or_default()
}

/// A saved session whose recorded working directory is gone. History stays
/// readable, but every execution or mutation path stays closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MissingWorkspace {
    /// The recorded display workspace, which may still exist when another
    /// folder of a multi-folder project is gone.
    pub path: std::path::PathBuf,
    /// The folder or worktree path that actually disappeared.
    pub missing_path: std::path::PathBuf,
    pub reason: String,
}

/// Build a writable selection only from a genuine provider catalog.
///
/// A missing-workspace display snapshot may contain a force-enabled disabled
/// provider or a synthetic empty-URL placeholder; this rejects both so a
/// display-only entry can never be promoted into an executing binding.
fn writable_selection(
    providers: Vec<deepseek_code_core::native_engine::provider_manager::Provider>,
    provider_id: &str,
    model: &str,
) -> Result<Selection> {
    let provider = providers
        .iter()
        .find(|provider| provider.id == provider_id && provider.enabled)
        .context("selected provider is not enabled")?;
    anyhow::ensure!(
        deepseek_code_core::native_engine::provider_manager::resolve_model_selection(
            &provider.models,
            model
        )
        .is_some(),
        "selected model is not enabled"
    );
    Ok(Selection {
        providers,
        provider_id: provider_id.to_owned(),
        model: model.to_owned(),
    })
}

/// Whether a slash command only inspects the saved conversation.
///
/// Kept as one explicit boundary so a missing-directory session cannot mutate
/// the session, start hooks, run tools or open a mutating picker.
pub(crate) fn allowed_in_missing_workspace_readonly(command: &str, argument: &str) -> bool {
    let command = crate::command_catalog::canonical(command.trim());
    let argument = argument.trim();
    match command {
        "/resume" | "/history" | "/export" | "/copy" | "/copy-session-id" | "/context"
        | "/cost" | "/usage" | "/status" | "/sessions" | "/help" | "/vim"
        | "/scroll-speed" => true,
        "/exit" | "/quit" | "/agents" | "/subagents" => argument.is_empty(),
        "/theme" | "/color" | "/output-style" => argument.is_empty(),
        "/tasks" => {
            let mut parts = argument.split_whitespace();
            match parts.next() {
                None => true,
                Some(
                    "list" | "running" | "completed" | "failed" | "sessions" | "records",
                ) => parts.next().is_none(),
                Some("show") => true,
                _ => false,
            }
        }
        _ => false,
    }
}

/// Keep filesystem text from injecting terminal control sequences.
pub(crate) fn terminal_safe(value: &str) -> String {
    value.chars().filter(|ch| !ch.is_control()).collect()
}

/// The read-only action a REPL line would perform, or `None` when it is safe.
pub(crate) fn missing_workspace_rejected_action(line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    if line.starts_with('!') {
        return Some("shell commands".into());
    }
    if is_memory_note(line) {
        return Some("memory notes".into());
    }
    let (command, argument) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let canonical = crate::command_catalog::canonical(command);
    if canonical.starts_with('/') {
        if allowed_in_missing_workspace_readonly(canonical, argument) {
            return None;
        }
        return Some(format!("`{canonical}`"));
    }
    if argument.trim().is_empty()
        && matches!(
            canonical,
            "exit" | "quit" | ".exit" | ":q" | "help" | ".help" | ":h" | "status"
                | ".status" | "history" | ".history"
        )
    {
        return None;
    }
    Some("the prompt".into())
}

pub(crate) enum McpHost<'a> {
    Local,
    RemoteWorker,
    Resident(&'a WorkerMcp),
}

impl TryFrom<&Cli> for RequestLaunch {
    type Error = anyhow::Error;

    fn try_from(cli: &Cli) -> Result<Self> {
        Ok(Self {
            system: cli.system_prompt_text()?,
            schema: cli.response_schema()?,
            effort: cli.effort.clone(),
            max_tokens: cli.max_tokens,
        })
    }
}

pub struct Session {
    startup_wal: std::sync::Mutex<Option<deepseek_code_core::db::session_store::WalHold>>,
    launch_tool_rules:
        std::collections::HashMap<String, deepseek_code_core::permissions::rules::PermissionAction>,
    request_launch: std::sync::Mutex<RequestLaunch>,
    pub(crate) binding_requester: String,
    launch_binding_rejected: bool,
    pub(crate) binding: deepseek_code_core::native_engine::session_binding::ActiveBinding,
    /// Restored sessions wait for explicit input before allowing idle model work.
    waiting_for_continue: std::sync::atomic::AtomicBool,
    /// The last queued input when that wait began. A message the user sends
    /// afterwards is explicit input; what was queued before is not.
    inputs_before_wait: std::sync::atomic::AtomicI64,
    /// Claimed notices may arrive just after a resumed screen displayed their committed rows.
    pub(crate) replayed_peer_notices: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    /// Model requests spent in the current user-submitted run, for `--max-requests`.
    run_model_requests: std::sync::atomic::AtomicU64,
    /// Turns started in that run, for `--max-turns` and the result's `num_turns`.
    run_turns: std::sync::atomic::AtomicU64,
    /// Model requests already reported by that run's earlier results.
    run_reported_requests: std::sync::atomic::AtomicU64,
    /// `-p --output-format json` holds each result until no managed work can
    /// wake another turn, so stdout stays one JSON document.
    defer_json_result: std::sync::atomic::AtomicBool,
    pending_json_result: std::sync::Mutex<Option<Value>>,
    background_counts:
        std::sync::Mutex<Option<(String, crate::background_commands::BackgroundCounts)>>,
    /// Runtime-only options of the latest worker turn, retained for internal wakes.
    pub(crate) idle_launch: Option<(String, Arc<Cli>)>,
    pub(crate) pending_suggestion: std::sync::Mutex<Option<crate::prompt_suggestion::Pending>>,
    pub(crate) sdk_permissions: Option<Arc<crate::sdk::Permissions>>,
    pub(crate) sdk_interrupt: Option<tokio::sync::watch::Receiver<bool>>,
    pub(crate) sdk_content: Option<Value>,
    /// The next turn carries a `headless::GoalTurn`.
    pub(crate) goal_turn: std::sync::atomic::AtomicBool,
    /// Stream-json user frames steered into the running turn, keyed by their
    /// handoff message id, replayed when the engine delivers them.
    pub(crate) sdk_steered_replays: Arc<std::sync::Mutex<std::collections::HashMap<String, Value>>>,
    pub(crate) initial_hook_message: Option<String>,
    /// One-shot user prompt to auto-submit on the next REPL iteration for the
    /// matching session id (e.g. launching an AI database search session).
    pending_initial_prompt: Option<(String, String)>,
    pub(crate) sdk_overrides: crate::sdk_initialization::Overrides,
    pub(crate) sdk_hooks: Option<crate::sdk_hooks::Runtime>,
    pub(crate) sdk_mcp: Arc<deepseek_code_core::mcp::sdk::Runtime>,
    pub(crate) sdk_mcp_transport: Option<Arc<crate::sdk_mcp::Transport>>,
    pub id: String,
    pub store: SessionStore,
    pub engine: NativeEngine,
    pub(crate) paths: RuntimePaths,
    pub(crate) permissions: Arc<deepseek_code_core::permissions::PermissionManager>,
    pub(crate) ide: Arc<deepseek_code_core::services::ide::IdeClient>,
    mcp: Option<Arc<McpServerManager>>,
    mcp_ready: Arc<tokio::sync::OnceCell<()>>,
    mcp_gate: Arc<Mutex<()>>,
    mcp_client: Mutex<deepseek_code_core::services::session_worker::McpClient>,
    extension_watch: Mutex<Option<deepseek_code_core::mcp::extension_watch::ExtensionWatch>>,
    /// Provider whose entry in this manager was populated using startup options.
    pub(crate) startup_provider: Option<crate::config::StartupProvider>,
    has_saved_providers: bool,
    /// The last provider catalog known to be genuinely writable. A read-only
    /// display snapshot is never stored here, so recreating a directory cannot
    /// promote a synthetic or force-enabled provider into a live binding.
    real_providers: Option<Vec<deepseek_code_core::native_engine::provider_manager::Provider>>,
    pub(crate) auto_route: bool,
    /// Host authority to select ordinary bypass; enabled for normal CLI launches.
    pub(crate) bypass_available: bool,
    /// Launched with `--full-access`: bypass mode is Full Access.
    pub(crate) full_access: bool,
    providers: Arc<Mutex<ProviderManager>>,
    pub(crate) workspace: std::path::PathBuf,
    /// Display-only reason the saved directory cannot be written.
    missing_workspace: Option<MissingWorkspace>,
    lifecycle_owned: bool,
    /// Whether this host owned lifecycle hooks before a missing-directory
    /// session temporarily suspended them.
    host_lifecycle_owned: bool,
    pub(crate) local_vault_input: bool,
    pub(crate) worker_vault_hint: Option<deepseek_code_core::services::session_worker::VaultHint>,
    remote_relay: std::sync::Mutex<Option<deepseek_code_core::services::remote_control::Relay>>,
    /// Registry incarnation owned by this session; closed on resume or teardown.
    pub(crate) coordination:
        Option<deepseek_code_core::services::local_coordination::RegistryGuard>,
    /// Launch decision retained so a later incarnation registers the same root.
    coordination_context: Option<crate::local_coordination::CoordinationContext>,
    /// Whether this session registers itself or a host owns the only row.
    coordination_mode: crate::local_coordination::RegistrationMode,
}

/// Publishes `Active` for one turn and `Idle` on every exit, including errors
/// and cancellation. Only the typed activity value is ever published.
struct CoordinationActivity<'a>(
    Option<&'a deepseek_code_core::services::local_coordination::RegistryGuard>,
);

impl<'a> CoordinationActivity<'a> {
    fn new(
        guard: Option<&'a deepseek_code_core::services::local_coordination::RegistryGuard>,
    ) -> Self {
        if let Some(guard) = guard {
            guard.set_activity(deepseek_code_core::services::local_coordination::Activity::Active);
        }
        Self(guard)
    }
}

impl Drop for CoordinationActivity<'_> {
    fn drop(&mut self) {
        if let Some(guard) = self.0 {
            guard.set_activity(deepseek_code_core::services::local_coordination::Activity::Idle);
        }
    }
}

/// Takes back what the model has not read, steered or Tab-queued, in the order
/// it was sent. Background task notifications are not the user's to take back.
pub(crate) fn recall_queued(
    session: &Session,
    input: &mut Option<TerminalInput>,
    shown: &[String],
) -> Result<Vec<String>> {
    let mut recalled = session.selected_session()?.recall_cli_prompts()?;
    if let Some(input) = input.as_mut() {
        recalled.extend(input.take_prompts(shown));
    }
    recalled.sort_by_key(|text| {
        shown
            .iter()
            .position(|sent| sent == text)
            .unwrap_or(usize::MAX)
    });
    Ok(recalled)
}

/// The producer supplies the provenance and the original human text, if any.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnOrigin<'a> {
    /// Scoped to the submitted frame, not a later hook, retry or goal step.
    App(&'a TurnOrigin<'a>, &'a Value),
    User(&'a str),
    Alias(&'a str),
    Generated,
    Delegation,
    McpPrompt,
    Scheduled,
    Queue(&'a str, &'a Value),
    Continuation,
    GoalContinuation,
    ErrorResume,
    InitialHook,
    HookWake,
}

impl<'a> TurnOrigin<'a> {
    pub(crate) fn permits_local_vault(self, explicit_local_input: bool, retry: bool) -> bool {
        // A typed queue row or App wrapper is not proof of terminal ownership.
        // A compaction retry can already contain steers from other producers.
        explicit_local_input && !retry && matches!(self, Self::User(_))
    }

    fn has_app_claim(self) -> bool {
        matches!(self, Self::App(_, identity) if !identity["claim"].is_null())
    }

    fn source(self) -> Self {
        match self {
            Self::App(origin, _) => *origin,
            _ => self,
        }
    }

    pub(crate) fn command_line(cli: &'a Cli, text: &'a str) -> Self {
        if let Some(literal) = cli.project_alias_input.as_deref() {
            return Self::Alias(literal);
        }
        match cli.generated_continuation {
            Some(crate::args::Continuation::Goal) => Self::GoalContinuation,
            Some(crate::args::Continuation::Resume) => Self::Continuation,
            Some(crate::args::Continuation::Delegation) => Self::Delegation,
            Some(crate::args::Continuation::McpPrompt) => Self::McpPrompt,
            Some(crate::args::Continuation::Scheduled) => Self::Scheduled,
            None if cli.prompt_origin
                == deepseek_code_core::services::background_sessions::PromptOrigin::Generated =>
            {
                Self::Generated
            }
            None => Self::User(cli.original_user_input.as_deref().unwrap_or(text)),
        }
    }

    pub(crate) fn worker_arguments(self, prompt: &str) -> Result<Vec<String>> {
        use crate::args::Continuation;
        use deepseek_code_core::services::background_sessions::PromptOrigin;
        let mut options = Vec::new();
        let provenance = match self {
            Self::Alias(literal) => {
                options.push(format!("--project-alias-input={literal}"));
                PromptOrigin::Generated
            }
            Self::User(raw) => {
                if raw != prompt {
                    options.push(format!("--original-user-input={raw}"));
                }
                PromptOrigin::Typed
            }
            Self::Generated => PromptOrigin::Generated,
            generated => {
                let continuation = match generated {
                    Self::GoalContinuation => Continuation::Goal,
                    Self::Continuation => Continuation::Resume,
                    Self::Delegation => Continuation::Delegation,
                    Self::McpPrompt => Continuation::McpPrompt,
                    Self::Scheduled => Continuation::Scheduled,
                    _ => bail!("This turn is already owned by the executing session"),
                };
                options.push(continuation.worker_argument().into());
                PromptOrigin::Generated
            }
        };
        options.extend(provenance.arguments(prompt));
        Ok(options)
    }

    fn admit(
        self,
        shard: &deepseek_code_core::db::session_store::SessionDb,
        display: &str,
        content: Option<&Value>,
    ) -> Result<String> {
        match self {
            Self::App(origin, identity) => {
                let literal = match *origin {
                    Self::Alias(raw) => Some(raw),
                    Self::User(raw) if self.has_app_claim() && content.is_none() => Some(raw),
                    _ => None,
                };
                shard.admit_prompt_with_identity(
                    display,
                    content,
                    origin.tag(),
                    literal,
                    Some(identity),
                )
            }
            Self::Alias(literal) => shard.admit_alias(display, content, literal),
            Self::Queue(tag, payload) => shard.admit_prompt(display, Some(payload), tag),
            _ => shard.admit_prompt(display, content, self.tag()),
        }
    }

    fn tag(self) -> &'a str {
        match self {
            Self::App(origin, _) => origin.tag(),
            Self::User(_) | Self::Alias(_) => "typed",
            Self::Generated => "generated",
            Self::Delegation => "delegation",
            Self::McpPrompt => "mcp_prompt",
            Self::Scheduled => "scheduled",
            Self::Queue(tag, _) => tag,
            Self::Continuation => "continuation",
            Self::GoalContinuation => "goal_continuation",
            Self::ErrorResume => "error_resume",
            Self::InitialHook | Self::HookWake => "hook",
        }
    }
}

// Attempt data is published only after optional recovery has settled.
#[derive(Default)]
struct TurnCompletion<'a> {
    admitted_message: Option<String>,
    queued: Option<&'a deepseek_code_core::services::input_queue::QueueItem>,
    suggestion: Option<(
        deepseek_code_core::native_engine::suggestion::SuggestionCapture,
        deepseek_code_core::session_files::suggestion::SuggestionTurn,
    )>,
    // Keep the original print failure even if saving the transcript, finishing
    // the turn timer, or publishing the result also fails.
    stdout_failure: Option<crate::terminal_output::StdoutWriteFailed>,
    status: Option<deepseek_code_core::db::turn_repo::TurnStatus>,
    failure: Option<Value>,
    sdk_result: Option<Value>,
    requests: Vec<Value>,
}

impl TurnCompletion<'_> {
    fn remember_stdout_failure(&mut self, error: &anyhow::Error) {
        if let Some(failure) = error.downcast_ref::<crate::terminal_output::StdoutWriteFailed>() {
            self.stdout_failure.get_or_insert_with(|| failure.clone());
        }
    }
}

/// Fill the same SDK contract for completed attempts and setup/recovery errors.
/// The reply after the latest tool call, or the whole text when the turn
/// ended without one.
fn final_reply(text: &str, start: usize) -> &str {
    match text.get(start..).map(str::trim_start) {
        Some(reply) if !reply.trim().is_empty() => reply,
        _ => text,
    }
}

fn complete_sdk_result(payload: Option<Value>, cost: f64) -> Value {
    let mut result = json!({"type":"result", "result":"", "usage":{}, "num_turns":0, "num_requests":0,
        "permission_denials":[], "structured_output":null, "stop_reason":null,
        "uuid":uuid::Uuid::new_v4().to_string()});
    if let Some(Value::Object(mut fields)) = payload {
        // Only the durable turn measurement supplies the final usage map.
        fields.remove("usage");
        for (key, value) in fields {
            result[&key] = value;
        }
    }
    // This is a session total, read once after all attempts were persisted.
    result["total_cost_usd"] = json!(cost);
    result
}

fn merge_attempt_results(previous: Option<Value>, next: Option<Value>) -> Value {
    let previous = complete_sdk_result(previous, 0.0);
    let mut next = complete_sdk_result(next, 0.0);
    next["num_requests"] = json!(next["num_requests"]
        .as_u64()
        .unwrap_or(0)
        .saturating_add(previous["num_requests"].as_u64().unwrap_or(0)));
    let mut denials = previous["permission_denials"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    denials.extend(
        next["permission_denials"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    );
    next["permission_denials"] = json!(denials);
    next
}

impl Session {
    pub(crate) fn background_counts(&self) -> crate::background_commands::BackgroundCounts {
        let mut cached = self
            .background_counts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some((session, counts)) = cached.as_ref() {
            if session == &self.id {
                return counts.clone();
            }
        }
        let counts = crate::background_commands::BackgroundCounts::start(
            self.paths.clone(),
            self.id.clone(),
            self.workspace.clone(),
        );
        *cached = Some((self.id.clone(), counts.clone()));
        counts
    }

    /// At handoff, include a shell that started after the last footer poll.
    pub(crate) async fn closing_shell_count(&self) -> usize {
        let (paths, id, workspace) = (self.paths.clone(), self.id.clone(), self.workspace.clone());
        tokio::task::spawn_blocking(move || {
            crate::background_commands::background_counts(&paths, &id, &workspace)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(|| self.background_counts().current())
        .0
    }

    /// Remote Control channel for tool approvals and interrupts during turns.
    pub(crate) fn set_remote_relay(
        &self,
        relay: Option<deepseek_code_core::services::remote_control::Relay>,
    ) {
        *self.remote_relay.lock().unwrap() = relay;
    }

    pub(crate) fn remote_relay(
        &self,
    ) -> Option<deepseek_code_core::services::remote_control::Relay> {
        self.remote_relay.lock().unwrap().clone()
    }

    pub(crate) fn remote_interrupts(
        &self,
    ) -> deepseek_code_core::services::remote_control::Interrupts {
        self.remote_relay()
            .map(|relay| relay.interrupts())
            .unwrap_or_default()
    }

    pub(crate) async fn apply_plugin_operation(&self, op: McpOp) -> Result<()> {
        let McpResult::Reloaded { notices } = self.mcp_call(op).await? else {
            bail!("Unexpected MCP plugin reload reply");
        };
        for (id, action) in notices {
            crate::compaction::notice(&format!("MCP: {id} {action}"));
        }
        Ok(())
    }

    pub async fn context_window(&self) -> Option<u32> {
        self.providers
            .lock()
            .await
            .resolve_selected(&self.binding_state().provider_id, &self.binding_state().model)
            .and_then(|resolved| resolved.model.context_window)
    }

    /// A non-SDK interactive host owns lifecycle hooks even while it inspects a
    /// missing directory. `lifecycle_owned` stays false so no hook runs against
    /// that directory, but a later writable resume restores SessionStart.
    pub(crate) fn remember_lifecycle_host(&mut self) {
        self.host_lifecycle_owned = true;
    }
}

#[cfg(test)]
mod background_transcript_tests;

#[cfg(test)]
mod event_tests;

#[cfg(test)]
mod missing_workspace_tests;

#[cfg(test)]
mod compaction_cancellation_tests;

#[cfg(test)]
mod recovery_result_tests;

#[cfg(test)]
mod request_usage_tests;

#[cfg(test)]
#[path = "session_binding_tests.rs"]
mod binding_tests;
#[cfg(test)]
#[path = "startup_contention_tests.rs"]
mod startup_contention_tests;

#[cfg(test)]
#[path = "session_origin_tests.rs"]
mod origin_tests;
