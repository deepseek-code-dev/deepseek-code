//! Real ToolScript → `ToolLoopExecutor` bridge.
//!
//! A script's `tools.call(name, args)` is dispatched through the executor's
//! normal preparation path (`prepare_tool_call_with`) and completion path
//! (`complete_tool_call_with`): loading policy, live permission mode, plan
//! reset, Pre/PostToolUse hooks, real permission prompts, path scope, file
//! state, MCP output and sandbox handling all apply exactly as for a
//! model-initiated call.
//!
//! Thread ownership: the accepted QuickJS runner is `!Send`, while the engine
//! spawns the executor future, so the VM runs on one dedicated thread with its
//! own current-thread runtime. Only `serde_json`/id/outcome data crosses the
//! bounded channels; no QuickJS handle leaves its thread and there is no
//! `unsafe Send/Sync`.

use super::calls::{timed, BodyTime};
use super::*;
use crate::toolscript::{
    Cancellation, ToolCallError, ToolCallHandler, ToolCallRequest, ToolScriptEngine,
    ToolScriptError, ToolScriptLimits, ToolScriptOutcome,
};
use anyhow::{anyhow, Context, Result};
use futures::stream::StreamExt;
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

/// Stack for the VM thread: QuickJS stack limit plus Rust/engine overhead.
const VM_STACK_BYTES: usize = 16 * 1024 * 1024;

/// One `tools.call` handed from the VM thread to the executor.
struct NestedRequest {
    name: String,
    args: Value,
    reply: oneshot::Sender<std::result::Result<Value, ToolCallError>>,
    /// Dropped together with the handler future. The executor selects on this
    /// to cancel an in-flight tool body when JS abandons or times out the call.
    alive: oneshot::Receiver<()>,
}

struct BridgeHandler {
    tx: mpsc::Sender<NestedRequest>,
}

/// Dropping this guard (the handler future ending or being dropped) wakes the
/// executor's per-call abandonment watcher.
struct AliveGuard(#[allow(dead_code)] Option<oneshot::Sender<()>>);

#[async_trait::async_trait]
impl ToolCallHandler for BridgeHandler {
    async fn call(
        &self,
        request: ToolCallRequest,
        _cancellation: Cancellation,
    ) -> std::result::Result<Value, ToolCallError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let (alive_tx, alive_rx) = oneshot::channel();
        let _alive = AliveGuard(Some(alive_tx));
        let sent = self
            .tx
            .send(NestedRequest {
                name: unqualified_tool_name(&request.name).to_owned(),
                args: request.args,
                reply: reply_tx,
                alive: alive_rx,
            })
            .await;
        if sent.is_err() {
            return Err(ToolCallError::new(
                "bridge_closed",
                "the tool executor stopped before this call could run",
            ));
        }
        match reply_rx.await {
            Ok(result) => result,
            Err(_) => Err(ToolCallError::new(
                "bridge_closed",
                "the tool executor dropped this call before it finished",
            )),
        }
    }
}

fn bridge_limits(execution_timeout: Duration) -> ToolScriptLimits {
    let concurrency = max_tool_concurrency().clamp(1, 16);
    ToolScriptLimits {
        max_source_bytes: 64 * 1024,
        max_script_args_bytes: 256 * 1024,
        max_args_bytes: 256 * 1024,
        max_call_result_bytes: 2 * 1024 * 1024,
        max_script_result_bytes: 2 * 1024 * 1024,
        max_log_bytes: 64 * 1024,
        max_concurrent_calls: concurrency,
        max_pending_calls: 32,
        max_tool_calls: 256,
        max_call_name_bytes: 128,
        max_boundary_depth: 64,
        max_diagnostic_bytes: 4096,
        execution_timeout,
        // One call may take all the time the script has.
        call_timeout: execution_timeout,
        memory_limit_bytes: 64 * 1024 * 1024,
        max_stack_size_bytes: 1024 * 1024,
    }
}

/// Lifecycle tools this bounded bridge cannot own. Rejected before prepare so a
/// tool `run_builtin` happens to know can never be admitted by accident.
const UNSUPPORTED_LIFECYCLE: &[&str] = &[
    // A script must not recursively start another script.
    "ToolScript",
    "Workflow",
    "ToolLoad",
    "AskUserQuestion",
    "Restart",
    "CompactContext",
    "ProposeGoal",
    "McpInstall",
    "team",
    "Skill",
    "PluginRun",
    "EnterPlanMode",
    "ExitPlanMode",
    "CronCreate",
    "CronDelete",
    "CronList",
    "ScheduleWakeup",
    "TeamCreate",
    "TeamDelete",
    "TeamSpawn",
    "TaskInput",
    "EnterWorktree",
    "ExitWorktree",
];

// Metadata queries need the owner's actual registry, not the private worker's.
pub(super) const CATALOG: &str = "ToolScriptCatalog";

// The set of builtins reviewed for script-local on-demand loading. Adding a
// new builtin to the general catalog must not silently opt it in.
pub(super) fn shortcut(name: &str) -> Option<&'static str> {
    Some(match name {
        "Bash" => "bash",
        "Read" => "read",
        "Write" => "write",
        "Edit" => "edit",
        "ApplyPatch" => "apply_patch",
        "Grep" => "grep",
        "Glob" => "glob",
        "LSP" => "lsp",
        "Agent" => "agent",
        "WebSearch" => "web_search",
        "WebFetch" => "web_fetch",
        "TodoRead" => "todo_read",
        "TodoWrite" => "todo_write",
        "TaskList" => "task_list",
        "TaskGet" => "task_get",
        "TaskStop" => "task_stop",
        "TaskCreate" => "task_create",
        "TaskUpdate" => "task_update",
        "Node" => "node",
        "Python" => "python",
        "ContextSearch" => "context_search",
        "SQLite" => "sqlite",
        "MySQL" => "mysql",
        "Postgres" => "postgres",
        "NotebookEdit" => "notebook_edit",
        "OcrImage" => "ocr_image",
        "SSH" => "ssh",
        "GitHub" => "github",
        "Browser" => "browser",
        "SendMessage" => "send_message",
        "ListAgents" => "list_agents",
        "brief" => "brief",
        _ if crate::mcp::states::server_of(name).is_some() => "mcp",
        _ => return None,
    })
}

pub(super) fn hosted(name: &str) -> bool {
    matches!(
        name,
        CATALOG | "LSP" | "Agent" | "SendMessage" | "ListAgents" | "ListSessions" | "SessionSend"
    ) || crate::mcp::states::server_of(name).is_some()
        // The page belongs to the session that owns the script: its host
        // runs the call, without the Vault or login links of a direct turn.
        || (name == "Browser" && crate::tools::browser::native::is_selected())
}

tokio::task_local! {
    pub(super) static HOSTED_NAME: String;
}

pub(super) fn is_hosted_call(name: &str) -> bool {
    HOSTED_NAME.try_with(|tool| tool == name).unwrap_or(false)
}

pub(super) fn unsupported_nested_tool(name: &str, input: &Value) -> Option<String> {
    if crate::super_agent::tester::assignment::tester_tool(name, input) {
        return Some("Call this tool directly from the assigned Tester turn".into());
    }
    if name == "lsp" || (name.starts_with("mcp__") && !hosted(name)) {
        return Some("Use the exact LSP or mcp__server__tool name".into());
    }
    if name == "Agent" {
        if input.get("backend").is_some() && input["backend"] != "native" {
            return Some("Call the standalone CLI backend directly outside ToolScript".into());
        }
        return (input["run_in_background"] == true
            || input["subagent_type"] == "fork"
            || input["agent_type"] == "fork")
            .then(|| {
                "ToolScript only supports foreground Agent calls, not forks or background agents"
                    .into()
            });
    }
    if name == "TaskUpdate" && input.get("handledFailures").is_some() {
        return Some("Acknowledge failure notifications in the owning turn, not a script".into());
    }
    if matches!(name, "Bash" | "Node" | "Python" | "SSH" | "DeepSeekCode")
        && (input["run_in_background"] == true || input["detach"] == true)
    {
        return Some(format!(
            "{name} run_in_background is not supported inside a ToolScript; the managed shell would outlive the script."
        ));
    }
    let delegation = super::delegation::definitions()
        .iter()
        .any(|tool| tool.name == name);
    if delegation || UNSUPPORTED_LIFECYCLE.contains(&name) {
        return Some(format!(
            "{name} is not supported inside a ToolScript in this increment (durable task ownership is required)."
        ));
    }
    None
}

/// A call in admission order.
struct Slot {
    hosted: bool,
    occurrence: String,
    name: String,
    /// Post-hook effective input, filled by prepare.
    effective: Value,
    approved: bool,
    pre_contexts: Option<Vec<String>>,
    reply: oneshot::Sender<std::result::Result<Value, ToolCallError>>,
    alive: Option<oneshot::Receiver<()>>,
    concurrent: bool,
    step: Option<CallStep>,
    /// The attempted call was refused after its effective (post-hook) input was
    /// known, e.g. a PreToolUse rewrite that turns Bash into a managed
    /// background task.
    rejected: Option<String>,
    /// When a call answered during prepare ran; other bodies report their own.
    inline_time: Option<BodyTime>,
    /// The JS promise disappeared (settled script, per-call timeout or
    /// cancellation) before this slot reached its body.
    abandoned: bool,
}

enum BodyResult {
    Finished(Value, String, bool),
    Ran(Result<Value>, BodyTime),
    Abandoned,
}

impl std::fmt::Debug for BodyResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BodyResult::Finished(_, output, failed) => write!(f, "Finished({failed}: {output})"),
            BodyResult::Ran(Ok(value), _) => write!(f, "Ran(ok: {value})"),
            BodyResult::Ran(Err(error), _) => write!(f, "Ran(err: {error})"),
            BodyResult::Abandoned => write!(f, "Abandoned"),
        }
    }
}

struct VmThread {
    handle: Option<std::thread::JoinHandle<()>>,
    cancellation: Cancellation,
}

impl VmThread {
    fn new(handle: std::thread::JoinHandle<()>, cancellation: Cancellation) -> Self {
        Self {
            handle: Some(handle),
            cancellation,
        }
    }

    async fn join(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = tokio::task::spawn_blocking(move || handle.join()).await;
        }
    }

    async fn shutdown_and_join(&mut self) {
        self.cancellation.cancel();
        self.join().await;
    }
}

impl Drop for VmThread {
    fn drop(&mut self) {
        // The bridge future itself was dropped (turn cancellation). Stop the
        // script; the VM thread exits through the interrupt hook and is
        // detached. No completion is reported on this path. A joined thread has
        // already reported its result: cancelling then would make the caller
        // record a script that failed by itself as cancelled.
        if self.handle.is_some() {
            self.cancellation.cancel();
        }
    }
}

fn spawn_vm(
    engine: Arc<ToolScriptEngine>,
    source: String,
    args: Value,
    cancellation: Cancellation,
    done: oneshot::Sender<std::result::Result<ToolScriptOutcome, ToolScriptError>>,
) -> Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("toolscript-vm".into())
        .stack_size(VM_STACK_BYTES)
        .spawn(move || {
            let result = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(engine.run(&source, &args, &cancellation)),
                Err(error) => Err(ToolScriptError::Engine {
                    message: format!("cannot start the ToolScript runtime: {error}"),
                }),
            };
            let _ = done.send(result);
        })
        .context("cannot start the ToolScript VM thread")
}

fn script_outcome(
    result: std::result::Result<
        std::result::Result<ToolScriptOutcome, ToolScriptError>,
        oneshot::error::RecvError,
    >,
) -> Result<ToolScriptOutcome> {
    match result {
        Ok(Ok(outcome)) => Ok(outcome),
        Ok(Err(error)) => Err(anyhow!("{error}")),
        Err(_) => Err(anyhow!(
            "the ToolScript VM stopped without reporting a result"
        )),
    }
}

fn failure_code(output: &str) -> &'static str {
    let lower = output.to_ascii_lowercase();
    if lower.contains("is not supported inside a toolscript") {
        "unsupported_tool"
    } else if lower.contains("permission denied")
        || lower.starts_with("tool approval failed:")
        || lower.starts_with("hook requested permission:")
    {
        "permission_denied"
    } else if lower.contains("not allowed for this agent")
        || lower.contains("not loaded")
        || lower.contains("not part of this response")
        || lower.contains("turned off")
    {
        "tool_unavailable"
    } else if lower.contains("not allowed") || lower.contains("plan mode") {
        // Plan-mode refusals are permission denials even though the executor's
        // message does not use the word "permission".
        "permission_denied"
    } else {
        "tool_failed"
    }
}

impl ToolLoopExecutor {
    /// Runs one script with the default time limit.
    pub(in crate::native_engine) async fn run_toolscript(
        &mut self,
        source: &str,
        args: &Value,
        parent_tool_use_id: &str,
        cancellation: &Cancellation,
    ) -> Result<ToolScriptOutcome> {
        let limit = Duration::from_millis(crate::tools::toolscript::DEFAULT_TIMEOUT_MS);
        self.run_toolscript_within(limit, source, args, parent_tool_use_id, cancellation)
            .await
    }

    /// Runs one script through the real executor. Internal entry point for the
    /// engine integration tests and the future model-visible tool; it is not
    /// registered as a tool by itself.
    pub(in crate::native_engine) async fn run_toolscript_within(
        &mut self,
        time_limit: Duration,
        source: &str,
        args: &Value,
        parent_tool_use_id: &str,
        cancellation: &Cancellation,
    ) -> Result<ToolScriptOutcome> {
        let limits = bridge_limits(time_limit);
        limits
            .validate()
            .map_err(|error| anyhow!("invalid ToolScript bridge limits: {error}"))?;
        let (tx, mut rx) = mpsc::channel::<NestedRequest>(limits.max_pending_calls);
        let (done_tx, mut done_rx) = oneshot::channel();
        let handler: Arc<dyn ToolCallHandler> = Arc::new(BridgeHandler { tx });
        let engine = Arc::new(
            ToolScriptEngine::with_limits(handler, limits)
                .map_err(|error| anyhow!("cannot create the ToolScript engine: {error}"))?
                .with_workspace_root(&self.workspace_cwd),
        );
        let handle = spawn_vm(
            engine,
            source.to_owned(),
            args.clone(),
            cancellation.clone(),
            done_tx,
        )?;
        let mut vm = VmThread::new(handle, cancellation.clone());
        let mut sequence = 0u64;

        loop {
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    // Queued requests are dropped unexecuted; the VM stops.
                    drop(rx);
                    vm.shutdown_and_join().await;
                    return Err(anyhow!("ToolScript execution was cancelled"));
                }
                result = &mut done_rx => {
                    vm.join().await;
                    return script_outcome(result);
                }
                maybe = rx.recv() => {
                    match maybe {
                        // All senders are gone: the VM has finished or is
                        // finishing. Its result is the authoritative outcome.
                        None => {
                            let result = (&mut done_rx).await;
                            vm.join().await;
                            return script_outcome(result);
                        }
                        Some(first) => {
                            let mut group = vec![first];
                            while group.len() < max_tool_concurrency() {
                                match rx.try_recv() {
                                    Ok(next) => group.push(next),
                                    Err(_) => {
                                        // Simultaneously issued calls
                                        // (Promise.all, or several unawaited
                                        // calls) can arrive a few microseconds
                                        // apart. A 1 ms gather window lets them
                                        // share one admission group, so later
                                        // calls get a start and a terminal
                                        // record even if the first blocks.
                                        match tokio::time::timeout(
                                            Duration::from_millis(1),
                                            rx.recv(),
                                        )
                                        .await
                                        {
                                            Ok(Some(next)) => group.push(next),
                                            _ => break,
                                        }
                                    }
                                }
                            }
                            let finished =
                                self.run_nested_group(group, parent_tool_use_id, &mut sequence, cancellation).await?;
                            if !finished {
                                drop(rx);
                                vm.shutdown_and_join().await;
                                return Err(anyhow!("ToolScript execution was cancelled"));
                            }
                        }
                    }
                }
            }
        }
    }

    async fn emit_start(&self, occurrence: &str, name: &str, input: &Value) {
        // Only the script gets the values; the record and the screen need none.
        let mut tool_input = crate::tools::bash_credentials::display_input(name, input.clone());
        crate::services::compaction::credentials::unseen(&mut tool_input);
        let _ = self
            .event_tx
            .send(EngineEvent::ToolUseStart {
                tool_use_id: occurrence.to_owned(),
                tool_name: name.to_owned(),
                tool_input,
                text_before: String::new(),
                display_title: None,
            })
            .await;
    }

    async fn emit_origin(&self, occurrence: &str, parent: &str, sequence: u64) {
        let _ = self
            .event_tx
            .send(EngineEvent::NestedToolCall {
                tool_use_id: occurrence.to_owned(),
                parent_tool_use_id: parent.to_owned(),
                sequence,
            })
            .await;
    }

    async fn emit_done(
        &self,
        occurrence: &str,
        name: &str,
        input: &Value,
        output: &str,
        failed: bool,
    ) {
        let mut tool_input = input.clone();
        let mut output = output.to_owned();
        if name == "Bash" {
            crate::tools::bash_credentials::completed(&mut tool_input, &mut output);
        }
        crate::services::compaction::credentials::unseen(&mut tool_input);
        let mut record = Value::String(output);
        crate::services::compaction::credentials::unseen(&mut record);
        let output = record.as_str().unwrap_or_default().to_owned();
        let _ = self
            .event_tx
            .send(EngineEvent::ToolUseDone {
                tool_use_id: occurrence.to_owned(),
                tool_name: name.to_owned(),
                tool_input,
                output,
                is_error: failed,
            })
            .await;
    }

    /// Admits one drained group. Returns `false` when cancellation interrupted
    /// an owned batch and the caller must stop the run.
    async fn run_nested_group(
        &mut self,
        requests: Vec<NestedRequest>,
        parent: &str,
        sequence: &mut u64,
        cancellation: &Cancellation,
    ) -> Result<bool> {
        let mut slots: Vec<Slot> = Vec::new();
        for mut request in requests {
            // The JS promise was already abandoned, so this call must never
            // reach prepare or a tool body.
            if request.reply.is_closed() {
                continue;
            }
            let occurrence = self.next_invocation_id();
            *sequence += 1;
            let seq = *sequence;
            // The nested identity is durable before any row can be created, so
            // a crash can never leave a row that reopen would treat as a
            // provider-issued tool call.
            self.emit_origin(&occurrence, parent, seq).await;
            if request.name == "ApplyPatch" {
                if let Some(whole) = self.expand_patch(&request.args) {
                    request.args = whole;
                }
            }
            self.emit_start(&occurrence, &request.name, &request.args)
                .await;

            if let Some(reason) = unsupported_nested_tool(&request.name, &request.args) {
                // Independent failure record: the attempt happened, it was
                // refused before any side effect.
                self.emit_done(&occurrence, &request.name, &request.args, &reason, true)
                    .await;
                let _ = request
                    .reply
                    .send(Err(ToolCallError::new("unsupported_tool", reason)));
                continue;
            }
            let concurrent = self.is_concurrency_safe(&request.name, &request.args);
            slots.push(Slot {
                hosted: self.host_nested(&request.name, &request.args),
                occurrence,
                name: request.name,
                effective: request.args,
                approved: false,
                pre_contexts: None,
                reply: request.reply,
                alive: Some(request.alive),
                concurrent,
                step: None,
                rejected: None,
                inline_time: None,
                abandoned: false,
            });
        }
        if slots.is_empty() {
            return Ok(true);
        }

        // Consecutive concurrency-safe calls may run together; a mutating call
        // always stands alone in admission order. This is the pre-prepare
        // grouping; each batch re-checks its effective inputs after hooks.
        let mut batches: Vec<Vec<Slot>> = Vec::new();
        for slot in slots {
            match batches.last_mut() {
                Some(batch)
                    if batch.last().is_some_and(|last| last.concurrent) && slot.concurrent =>
                {
                    batch.push(slot)
                }
                _ => batches.push(vec![slot]),
            }
        }
        let mut cancelled = false;
        for batch in batches {
            if cancelled {
                // Every later admitted call already has a start; drain it to a
                // truthful terminal record instead of dropping it silently.
                let _ = self.finish_nested_batch(batch, Vec::new(), true).await?;
                continue;
            }
            if !self.run_nested_batch(batch, cancellation).await? {
                cancelled = true;
            }
        }
        Ok(!cancelled)
    }

    /// Prepares one pre-grouped batch, re-classifies it by its post-hook
    /// effective inputs, then runs each resulting run. Mutating calls are always
    /// alone, so a hook rewrite cannot make a mutation overlap a neighbour.
    async fn run_nested_batch(
        &mut self,
        batch: Vec<Slot>,
        cancellation: &Cancellation,
    ) -> Result<bool> {
        let mut slots = batch;
        let cancelled = self.prepare_nested_slots(&mut slots, cancellation).await;
        if cancelled {
            return self.finish_nested_batch(slots, Vec::new(), true).await;
        }
        for slot in &mut slots {
            slot.concurrent = matches!(slot.step, Some(CallStep::Builtin(..)))
                && slot.rejected.is_none()
                && !slot.abandoned
                && self.is_concurrency_safe(&slot.name, &slot.effective);
        }
        let mut runs: Vec<Vec<Slot>> = Vec::new();
        for slot in slots {
            match runs.last_mut() {
                Some(run) if run.last().is_some_and(|last| last.concurrent) && slot.concurrent => {
                    run.push(slot)
                }
                _ => runs.push(vec![slot]),
            }
        }
        let mut interrupted = false;
        for run in runs {
            if interrupted {
                let _ = self.finish_nested_batch(run, Vec::new(), true).await?;
                continue;
            }
            let mut run_slots = run;
            let (bodies, stop) = self.run_bodies(&mut run_slots, cancellation).await;
            if !self.finish_nested_batch(run_slots, bodies, stop).await? {
                interrupted = true;
            }
        }
        Ok(!interrupted)
    }

    pub(super) async fn execute_hosted_call(
        &mut self,
        name: &str,
        input: &Value,
        id: &str,
    ) -> (Value, String, bool) {
        if name == CATALOG {
            return match self.toolscript_catalog(input) {
                Ok(value) => (input.clone(), value.to_string(), false),
                Err(error) => (input.clone(), error.to_string(), true),
            };
        }
        let mut result = HOSTED_NAME
            .scope(
                name.into(),
                Box::pin(self.execute_tool_call(name, input, id)),
            )
            .await;
        if let Some(content) = self.mcp_outputs.remove(id) {
            // The UI summary can discard structuredContent. Use the normalized
            // post-hook payload without server metadata or binary images.
            result.1 = content.openai_text();
        }
        result
    }

    // The owner holds the versioned memory store and its read stamps. This is
    // routing only; the owner independently classifies the entire request.
    fn host_nested(&self, name: &str, input: &Value) -> bool {
        let path = match name {
            "Read" => input["file_path"].as_str(),
            "ApplyPatch" => input["patch"].as_str().and_then(|patch| {
                patch.lines().find_map(|line| line.strip_prefix("*** Add File: ")
                    .or_else(|| line.strip_prefix("*** Update File: ")))
            }),
            _ => return hosted(name),
        };
        path.and_then(|p| std::path::Path::new(p).parent())
            .is_some_and(|dir| dir.ends_with("data/memory/deploy"))
    }

    async fn prepare_nested_call(&mut self, name: &str, input: &Value, id: &str) -> PreparedCall {
        if !self.host_nested(name, input) {
            let prepare = self.prepare_tool_call_with(name, input, id, id);
            return if shortcut(name).is_some() {
                HOSTED_NAME.scope(name.into(), prepare).await
            } else {
                prepare.await
            };
        }
        // Run both hook phases in one place. A mobile or in-process VM already
        // has the owner's executor and doesn't need the worker transport.
        let run = async {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            if let Some(bridge) = &self.toolscript_approval {
                return self.request_hosted_tool(bridge, name, input, id).await;
            }
            Ok::<_, anyhow::Error>(self.execute_hosted_call(name, input, id).await)
        };
        let (result, inline_duration) = timed(run).await;
        PreparedCall {
            pre_contexts: None,
            step: CallStep::Finished(
                result.unwrap_or_else(|e| (input.clone(), format!("{e:#}"), true)),
            ),
            inline_duration,
        }
    }

    /// Runs the prepare step for every slot in admission order. Returns whether
    /// whole-script cancellation interrupted it.
    async fn prepare_nested_slots(
        &mut self,
        slots: &mut [Slot],
        cancellation: &Cancellation,
    ) -> bool {
        // Prepare serially: permission prompts, hooks and policy stay ordered.
        // `ToolUseStart` was already emitted, so a prompt appears against a call
        // that is visibly in progress.
        let mut cancelled = false;
        for slot in slots.iter_mut() {
            if cancelled {
                slot.abandoned = true;
                continue;
            }
            // Clone the call identity before borrowing the liveness receiver,
            // so prepare can borrow both `slot` disjointly.
            let name = slot.name.clone();
            let effective = slot.effective.clone();
            let occurrence = slot.occurrence.clone();
            enum Prepared {
                Done(Box<PreparedCall>),
                Cancelled,
                Abandoned,
            }
            let outcome = {
                let alive = slot.alive.as_mut();
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => Prepared::Cancelled,
                    // A script that settles while this call waits for a
                    // permission prompt or hook must not leave the executor
                    // blocked: the dropped host future is the signal.
                    _ = async {
                        match alive {
                            Some(receiver) => { let _ = receiver.await; }
                            None => futures::future::pending::<()>().await,
                        }
                    } => Prepared::Abandoned,
                    prepared = crate::super_agent::tester::assignment::NESTED_CALL.scope((), self.prepare_nested_call(
                        &name,
                        &effective,
                        &occurrence,
                    )) => Prepared::Done(Box::new(prepared)),
                }
            };
            match outcome {
                Prepared::Cancelled => {
                    slot.abandoned = true;
                    cancelled = true;
                }
                Prepared::Abandoned => {
                    slot.abandoned = true;
                }
                Prepared::Done(prepared) => {
                    match &prepared.step {
                        CallStep::Finished(result) => {
                            slot.effective = result.0.clone();
                        }
                        CallStep::Builtin(input, approved) => {
                            slot.effective = input.clone();
                            slot.approved = *approved;
                        }
                    }
                    slot.pre_contexts = prepared.pre_contexts;
                    slot.inline_time = Some(prepared.inline_duration);
                    slot.step = Some(prepared.step);
                    // A PreToolUse hook may rewrite the input after the initial
                    // name/argument check. Revalidate the effective arguments
                    // before any body can run, so a rewritten managed-background
                    // Bash cannot escape the bounded bridge.
                    if matches!(slot.step, Some(CallStep::Builtin(..))) {
                        if let Some(reason) = unsupported_nested_tool(&slot.name, &slot.effective) {
                            slot.rejected = Some(reason);
                        }
                    }
                }
            }
        }
        cancelled
    }

    /// Runs the builtin bodies of one prepared batch with bounded concurrency.
    ///
    /// The `&self` borrow is confined here so the caller can complete and
    /// record results with `&mut self` afterwards.
    async fn run_bodies(
        &self,
        slots: &mut [Slot],
        cancellation: &Cancellation,
    ) -> (Vec<Option<BodyResult>>, bool) {
        let mut bodies: Vec<Option<BodyResult>> = (0..slots.len()).map(|_| None).collect();
        let cwd = self.get_workspace_cwd().to_owned();
        let mut queue: Vec<(usize, futures::future::BoxFuture<'_, BodyResult>)> = Vec::new();
        for (index, slot) in slots.iter_mut().enumerate() {
            if slot.abandoned
                || slot.rejected.is_some()
                || !matches!(slot.step, Some(CallStep::Builtin(..)))
            {
                continue;
            }
            let Some(mut alive) = slot.alive.take() else {
                continue;
            };
            // Re-check abandonment before constructing the body: a synchronous
            // Edit/Write must not run after the JS caller already went away.
            if matches!(alive.try_recv(), Err(oneshot::error::TryRecvError::Closed)) {
                bodies[index] = Some(BodyResult::Abandoned);
                continue;
            }
            let name = slot.name.clone();
            let input = slot.effective.clone();
            let approved = slot.approved;
            let cwd = cwd.clone();
            queue.push((
                index,
                Box::pin(async move {
                    let run = async {
                        let body = self.run_builtin_inner(&name, &input, &cwd, approved);
                        if name == "Node" {
                            // A UUID turn normally promotes a timed-out foreground
                            // process. Here the parent script owns it until exit.
                            crate::tools::background_shell::scope(None, body).await
                        } else {
                            body.await
                        }
                    };
                    tokio::select! {
                        // Abandonment is polled first: a body that would finish
                        // synchronously must observe a gone caller before it
                        // produces any effect.
                        biased;
                        _ = &mut alive => BodyResult::Abandoned,
                        (result, time) = timed(run) => BodyResult::Ran(result, time),
                    }
                }),
            ));
        }
        if queue.is_empty() {
            return (bodies, false);
        }

        // Bounded concurrency, but results are retained per completion: a
        // whole-batch cancellation drops only the bodies still running, never
        // a call that already changed a file and succeeded.
        let mut queue = queue.into_iter();
        let mut in_flight: futures::stream::FuturesUnordered<
            futures::future::BoxFuture<'_, (usize, BodyResult)>,
        > = futures::stream::FuturesUnordered::new();
        let mut exhausted = false;
        let limit = max_tool_concurrency().max(1);
        loop {
            while !exhausted && in_flight.len() < limit {
                match queue.next() {
                    Some((index, future)) => {
                        in_flight.push(Box::pin(async move { (index, future.await) }));
                    }
                    None => exhausted = true,
                }
            }
            if in_flight.is_empty() {
                break;
            }
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return (bodies, true),
                next = in_flight.next() => match next {
                    Some((index, result)) => bodies[index] = Some(result),
                    None => break,
                },
            }
        }
        (bodies, false)
    }

    async fn finish_nested_batch(
        &mut self,
        slots: Vec<Slot>,
        mut bodies: Vec<Option<BodyResult>>,
        cancelled: bool,
    ) -> Result<bool> {
        if bodies.is_empty() {
            bodies = (0..slots.len()).map(|_| None).collect();
        }
        // Complete serially and emit exactly one terminal event per attempt.
        for (index, slot) in slots.into_iter().enumerate() {
            let mut slot = slot;
            if let Some(reason) = slot.rejected.take() {
                self.emit_done(&slot.occurrence, &slot.name, &slot.effective, &reason, true)
                    .await;
                let _ = slot
                    .reply
                    .send(Err(ToolCallError::new("unsupported_tool", reason)));
                continue;
            }
            let step = slot.step.take();
            let ran = match step {
                Some(CallStep::Finished(result)) => {
                    BodyResult::Finished(result.0, result.1, result.2)
                }
                Some(CallStep::Builtin(..)) => match bodies[index].take() {
                    Some(body @ BodyResult::Ran(..)) => body,
                    _ => BodyResult::Abandoned,
                },
                None => BodyResult::Abandoned,
            };
            match ran {
                BodyResult::Abandoned => {
                    let message = "Tool call was cancelled or abandoned before it finished.";
                    self.emit_done(&slot.occurrence, &slot.name, &slot.effective, message, true)
                        .await;
                    let _ = slot
                        .reply
                        .send(Err(ToolCallError::new("cancelled", message)));
                }
                BodyResult::Finished(actual, output, failed) => {
                    if let Some(time) = slot.inline_time {
                        self.emit_tool_body_duration(&slot.occurrence, time).await;
                    }
                    if slot.hosted {
                        self.reply_after_completion(slot, actual, output, failed)
                            .await;
                        continue;
                    }
                    let contexts = slot.pre_contexts.take();
                    let (actual, output, failed) = self
                        .complete_tool_call_with(
                            &slot.name,
                            &slot.occurrence,
                            contexts,
                            (actual, output, failed),
                        )
                        .await;
                    self.reply_after_completion(slot, actual, output, failed)
                        .await;
                }
                BodyResult::Ran(result, time) => {
                    self.emit_tool_body_duration(&slot.occurrence, time).await;
                    let (output, failed) =
                        self.finish_builtin(&slot.name, &slot.effective, &slot.occurrence, result);
                    let contexts = slot.pre_contexts.take();
                    let (actual, output, failed) = self
                        .complete_tool_call_with(
                            &slot.name,
                            &slot.occurrence,
                            contexts,
                            (slot.effective.clone(), output, failed),
                        )
                        .await;
                    self.reply_after_completion(slot, actual, output, failed)
                        .await;
                }
            }
        }
        Ok(!cancelled)
    }

    async fn reply_after_completion(
        &self,
        slot: Slot,
        actual: Value,
        output: String,
        failed: bool,
    ) {
        self.emit_done(&slot.occurrence, &slot.name, &actual, &output, failed)
            .await;
        if failed {
            let _ = slot
                .reply
                .send(Err(ToolCallError::new(failure_code(&output), output)));
        } else {
            let _ = slot.reply.send(Ok(Value::String(output)));
        }
    }
}

#[cfg(test)]
mod abandoned_body_tests {
    use super::*;
    use crate::native_engine::engine_core::ReasoningMode;
    use crate::native_engine::provider_manager::ResolvedProvider;
    use serde_json::json;

    fn provider() -> ResolvedProvider {
        ResolvedProvider {
            provider: serde_json::from_value(json!({"id":"fixture","name":"fixture","base_url":"http://127.0.0.1:1","api_key":"unused","api_format":"openai","models":[],"enabled":true})).unwrap(),
            model: serde_json::from_value(json!({"id":"fixture","name":"fixture","enabled":true,"supports_vision":false,"supports_web_search":false})).unwrap(),
        }
    }

    fn executor(root: &std::path::Path, tx: mpsc::Sender<EngineEvent>) -> ToolLoopExecutor {
        let manager = crate::runtime::default_permissions();
        manager.set_mode(crate::permissions::PermissionMode::BypassPermissions);
        ToolLoopExecutor::new(
            provider(),
            vec![],
            None,
            64,
            tx,
            root.to_string_lossy().into_owned(),
            ReasoningMode::Standard,
        )
        .with_conv_id("alive-fixture".into())
        .with_permission_manager(manager)
    }

    #[test]
    fn node_policy_nested_node_foreground_is_allowed_background_is_refused() {
        assert!(unsupported_nested_tool("Node", &json!({"code":"console.log(1)"})).is_none());
        let refused = unsupported_nested_tool(
            "Node",
            &json!({"code":"console.log(1)","run_in_background":true}),
        )
        .expect("a managed Node shell must not outlive the script");
        assert!(refused.contains("Node run_in_background"), "{refused}");
        assert!(refused.contains("outlive"), "{refused}");
        // Bash keeps the same boundary.
        let bash = unsupported_nested_tool(
            "Bash",
            &json!({"command":"sleep 1","run_in_background":true}),
        )
        .expect("Bash background stays refused");
        assert!(bash.contains("Bash run_in_background"), "{bash}");
    }

    #[tokio::test]
    async fn a_prepared_mutation_with_a_gone_caller_never_runs() {
        let temp = tempfile::tempdir().unwrap();
        let (tx, _rx) = mpsc::channel(8);
        let executor = executor(temp.path(), tx);
        let input = json!({"file_path":"nope.txt","content":"must not exist"});
        let (reply, _reply_rx) = oneshot::channel();
        // The JS caller already went away before the body could start.
        let (alive_tx, alive_rx) = oneshot::channel();
        drop(alive_tx);
        let mut slots = vec![Slot {
            hosted: false,
            occurrence: "occ-abandoned".into(),
            name: "Write".into(),
            effective: input.clone(),
            approved: true,
            pre_contexts: None,
            reply,
            alive: Some(alive_rx),
            concurrent: false,
            step: Some(CallStep::Builtin(input, true)),
            rejected: None,
            inline_time: None,
            abandoned: false,
        }];
        let (bodies, interrupted) = executor.run_bodies(&mut slots, &Cancellation::new()).await;
        assert!(!interrupted);
        assert!(
            matches!(bodies[0], Some(BodyResult::Abandoned)),
            "{bodies:?}"
        );
        assert!(
            !temp.path().join("nope.txt").exists(),
            "an abandoned Write reached the filesystem"
        );
    }

    /// Private-seam test for the per-call alive receiver, distinct from the
    /// global `Cancellation`: it constructs one real Bash slot, waits for the
    /// fixture's own start barrier (`root.pid`), then drops the alive sender
    /// exactly as JS abandonment does. A real body is started, then dropped.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn dropping_the_alive_receiver_stops_a_started_bash_body() {
        use std::time::{Duration, Instant};

        fn read_pid(path: &std::path::Path) -> Option<u32> {
            std::fs::read_to_string(path).ok()?.trim().parse().ok()
        }
        fn proc_start(pid: u32) -> Option<u64> {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
            fields.get(19)?.parse().ok()
        }
        async fn wait_gone(pid: u32, start: u64, limit: Duration) -> bool {
            let deadline = Instant::now() + limit;
            loop {
                if proc_start(pid) != Some(start) {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        /// Test-only cleanup for a failed assertion: signals only the exact PID
        /// and start time the fixture published, never a pattern or group name.
        struct ExactCleanup(Vec<(u32, u64)>);
        impl Drop for ExactCleanup {
            fn drop(&mut self) {
                for (pid, start) in &self.0 {
                    if proc_start(*pid) == Some(*start) {
                        let _ = std::process::Command::new("kill")
                            .args(["-9", "--", &pid.to_string()])
                            .status();
                    }
                }
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (tx, mut rx) = mpsc::channel(8);
        let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let executor = executor(root, tx);
        let input = json!({"command":"echo $$ > root.pid; sleep 2; touch late.txt", "shell":"bash"});
        let (reply, _reply_rx) = oneshot::channel();
        let (alive_tx, alive_rx) = oneshot::channel();
        let mut slots = vec![Slot {
            hosted: false,
            occurrence: "occ-started".into(),
            name: "Bash".into(),
            effective: input.clone(),
            approved: true,
            pre_contexts: None,
            reply,
            alive: Some(alive_rx),
            concurrent: false,
            step: Some(CallStep::Builtin(input, true)),
            rejected: None,
            inline_time: None,
            abandoned: false,
        }];
        let barrier_root = root.to_path_buf();
        let barrier = async move {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some(pid) = read_pid(&barrier_root.join("root.pid")) {
                    let start = proc_start(pid).expect("the Bash body must be alive");
                    // No window between observing the identity and owning
                    // cleanup: if `run_bodies` panics, this future (and the
                    // guard it is about to return) is dropped, so the exact
                    // process is signalled even though no assertion ran.
                    let cleanup = ExactCleanup(vec![(pid, start)]);
                    drop(alive_tx);
                    return (cleanup, pid, start);
                }
                assert!(Instant::now() < deadline, "the Bash body never started");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let cancellation = Cancellation::new();
        let ((bodies, interrupted), (cleanup, pid, start)) =
            tokio::join!(executor.run_bodies(&mut slots, &cancellation), barrier);
        // `tokio::join!` keeps the completed branch's output even if the other
        // branch unwinds, so this guard owns cleanup until the last assertion.
        let _cleanup = cleanup;
        assert!(!interrupted);
        assert!(
            matches!(bodies[0], Some(BodyResult::Abandoned)),
            "{bodies:?}"
        );
        // Drop signals the group; the test waits for the OS afterwards.
        assert!(
            wait_gone(pid, start, Duration::from_secs(5)).await,
            "the started Bash outlived per-call abandonment"
        );
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(
            !root.join("late.txt").exists(),
            "a dropped body produced a late effect"
        );
        drop(drain);
    }
}
