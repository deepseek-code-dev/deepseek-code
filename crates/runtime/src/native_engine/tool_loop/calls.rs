//! One batch of tool calls: scheduling, preparation, completion and the text kept for the model.
use super::*;
use std::time::Instant;

/// When one tool body ran.
#[derive(Clone, Copy)]
pub(in crate::native_engine) struct BodyTime {
    started_at_ms: i64,
    pub(super) elapsed: Duration,
}

impl BodyTime {
    /// A call that ended just now.
    fn since(start: Instant) -> Self {
        let elapsed = start.elapsed();
        Self {
            started_at_ms: chrono::Utc::now().timestamp_millis() - elapsed.as_millis() as i64,
            elapsed,
        }
    }

    /// A call that never reached its body.
    fn none() -> Self {
        Self::since(Instant::now())
    }
}

pub(in crate::native_engine) async fn timed<T>(run: impl std::future::Future<Output = T>) -> (T, BodyTime) {
    let start = Instant::now();
    let result = run.await;
    (result, BodyTime::since(start))
}

/// Consecutive concurrency-safe calls form one batch; any other call is a batch of its own.
pub(super) fn tool_batches(calls: &[PendingToolCall]) -> Vec<&[PendingToolCall]> {
    deepseek_code_agent_core::tool_batches(calls, |call| call.concurrent).collect()
}

/// Like the reference CLI's DEEPSEEK_CODE_MAX_TOOL_USE_CONCURRENCY, default 10.
pub(super) fn max_tool_concurrency() -> usize {
    std::env::var("DEEPSEEK_CODE_MAX_TOOL_USE_CONCURRENCY")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(10)
}

pub(super) fn compact_tool_output(tool_name: &str, output: &str) -> String {
    let cleaned = model_tool_output(tool_name, output);
    let output = cleaned.as_str();
    match tool_name {
        "Edit" | "Write" | "MultiEdit" => {
            if output.len() > 500 {
                let safe_end = output
                    .char_indices()
                    .take(500)
                    .last()
                    .map(|(idx, ch)| idx + ch.len_utf8())
                    .unwrap_or(0);
                crate::performance::placeholder_preview::prefix(
                    output,
                    safe_end,
                    &format!("... (truncated, {} bytes total)", output.len()),
                )
            } else {
                output.to_string()
            }
        }
        _ => output.to_string(),
    }
}

/// Tells the model that an exact edit changed a file it has not seen as it is.
fn note_unknown_rest(value: &mut Value) {
    if let Some(Value::String(content)) = value.get_mut("content") {
        content.push_str("\nThe file was not read, or it changed since your last Read. Your edit matched its current text; Read it before relying on the rest.");
    }
}

impl ToolLoopExecutor {
    pub(crate) async fn execute_tool_call(
        &mut self,
        name: &str,
        input: &Value,
        id: &str,
    ) -> (Value, String, bool) {
        self.execute_tool_call_with(name, input, id, id).await.0
    }

    /// `id` is the occurrence identity used by events, persistence, hooks and
    /// permission prompts; `provider_id` stays the provider's raw id for
    /// outgoing protocol provenance.
    async fn execute_tool_call_with(
        &mut self,
        name: &str,
        input: &Value,
        id: &str,
        provider_id: &str,
    ) -> ((Value, String, bool), BodyTime) {
        let prepared = Box::pin(self.prepare_tool_call_with(name, input, id, provider_id)).await;
        let (ran, elapsed) = match prepared.step {
            CallStep::Builtin(input, _) if name == "CrpRunTest" => {
                let start = Instant::now();
                let result = match self.super_agent.clone() {
                    Some(runtime) => {
                        crate::super_agent::tester::submission::run(&runtime, self, input.clone())
                            .await
                    }
                    None => Err(anyhow::anyhow!("Use the assigned Tester session")),
                };
                let failed = result.is_err();
                (
                    (
                        input,
                        result
                            .map(|v| v.to_string())
                            .unwrap_or_else(|e| format!("Error: {e:#}")),
                        failed,
                    ),
                    BodyTime::since(start),
                )
            }
            CallStep::Finished(result) => (result, prepared.inline_duration),
            CallStep::Builtin(input, approved) => {
                self.run_prepared_builtin(name, &input, id, approved).await
            }
        };
        let result = self
            .complete_tool_call_with(name, id, prepared.pre_contexts, ran)
            .await;
        (result, elapsed)
    }

    /// Runs a call the host decided on, such as a bundled skill that drives
    /// Workflow. The switches still decide what the model may discover.
    pub(in crate::native_engine) async fn execute_host_tool(
        &mut self,
        name: &str,
        input: &Value,
        id: &str,
    ) -> (Value, String, bool) {
        let previous = self.host_tool.replace(name.to_owned());
        let ran = Box::pin(self.execute_tool_call(name, input, id)).await;
        self.host_tool = previous;
        ran
    }

    /// Runs the given calls in order, with each run of consecutive
    /// concurrency-safe calls executing together, like the reference CLI.
    /// Hooks, permission prompts and result bookkeeping stay serial; only the
    /// tool bodies overlap. Results follow the order of the calls.
    pub(super) async fn execute_tool_batch(
        &mut self,
        calls: &[PendingToolCall],
    ) -> Vec<(Value, String, bool)> {
        let mut results = self.run_tool_batch(calls).await;
        if let Some(hints) = &mut self.knowledge_hints {
            for (call, (input, output, failed)) in calls.iter().zip(&mut results) {
                if *failed {
                    continue;
                }
                for line in hints.for_result(
                    std::path::Path::new(&self.workspace_cwd),
                    &call.name,
                    input,
                    output,
                ) {
                    output.push('\n');
                    output.push_str(&line);
                    if let Some(content) = self.mcp_outputs.get_mut(&call.id) {
                        content.append_context(&line);
                    }
                }
            }
        }
        // Execution, permission checks and post-tool hooks keep the original
        // command. Only these returned copies feed display and replay.
        for (call, (input, output, _)) in calls.iter().zip(&mut results) {
            if call.name == "Bash" {
                crate::tools::bash_credentials::completed(input, output);
            } else if call.name == "Browser" {
                crate::tools::login_links::scrub_value(input);
                crate::tools::login_links::scrub(output);
            }
        }
        results
    }

    async fn run_tool_batch(&mut self, calls: &[PendingToolCall]) -> Vec<(Value, String, bool)> {
        let turn_cwd_guard = self.begin_turn_shell_cwd_batch(calls);
        if calls.len() < 2 || calls.iter().any(|call| call.name == "CrpRunTest") {
            let mut results = Vec::new();
            for call in calls {
                let (result, elapsed) = self
                    .execute_tool_call_with(&call.name, &call.input, &call.id, &call.provider_id)
                    .await;
                self.emit_tool_body_duration(&call.id, elapsed).await;
                results.push(result);
            }
            if let Some(guard) = turn_cwd_guard {
                guard.commit();
            }
            return results;
        }
        let results = self.run_parallel_calls(calls, false).await;
        if let Some(guard) = turn_cwd_guard {
            guard.commit();
        }
        results.into_iter().map(|(result, _)| result).collect()
    }

    /// A Bash commands list has a single outer history event. Its entries go
    /// through the same admission and hooks as separate calls, but report
    /// their individual body durations in the result instead of extra events.
    pub(super) async fn run_parallel_calls(
        &mut self,
        calls: &[PendingToolCall],
        bash_list: bool,
    ) -> Vec<((Value, String, bool), BodyTime)> {
        let mut prepared = Vec::with_capacity(calls.len());
        for call in calls {
            prepared.push(
                Box::pin(self.prepare_tool_call_with(
                    &call.name,
                    &call.input,
                    &call.id,
                    &call.provider_id,
                ))
                .await,
            );
        }
        let serial = bash_list
            && (self.sandbox_may_ask()
                || prepared.iter().any(|p| matches!(&p.step, CallStep::Builtin(input, _) if self.can_bridge_files("Bash", input))));
        let cwd = self.get_workspace_cwd();
        let mut pending = Vec::with_capacity(calls.len());
        let executor = &*self;
        for (call, prepared) in calls.iter().zip(&prepared) {
            pending.push(async move {
                let CallStep::Builtin(input, approved) = &prepared.step else {
                    return None;
                };
                if serial {
                    return None;
                }
                if bash_list {
                    if let Err(error) = executor.ensure_permission_continuation() {
                        return Some((Err(error), BodyTime::none()));
                    }
                }
                Some(timed(executor.run_builtin(&call.name, input, &call.id, cwd, *approved)).await)
            });
        }
        let runs: Vec<_> = futures::stream::iter(pending)
            .buffered(if bash_list {
                max_tool_concurrency().min(4)
            } else {
                max_tool_concurrency()
            })
            .collect()
            .await;
        let mut results = Vec::with_capacity(calls.len());
        for ((call, prepared), run) in calls.iter().zip(prepared).zip(runs) {
            let (ran, elapsed) = match (prepared.step, run) {
                (CallStep::Finished(result), _) => (result, prepared.inline_duration),
                (CallStep::Builtin(input, _), Some((result, elapsed))) => {
                    let (output, failed) =
                        self.finish_builtin(&call.name, &input, &call.id, result);
                    ((input, output, failed), elapsed)
                }
                (CallStep::Builtin(input, approved), None) => {
                    debug_assert!(serial);
                    match self.ensure_permission_continuation() {
                        Ok(()) => {
                            self.run_prepared_builtin(&call.name, &input, &call.id, approved)
                                .await
                        }
                        Err(error) => ((input, error.to_string(), true), BodyTime::none()),
                    }
                }
            };
            if !bash_list {
                self.emit_tool_body_duration(&call.id, elapsed).await;
            }
            results.push((
                self.complete_tool_call_with(&call.name, &call.id, prepared.pre_contexts, ran)
                    .await,
                elapsed,
            ));
        }
        results
    }

    pub(in crate::native_engine) async fn emit_tool_body_duration(&self, id: &str, time: BodyTime) {
        let _ = self
            .event_tx
            .send(EngineEvent::ToolBodyDuration {
                tool_use_id: id.to_owned(),
                started_at_ms: time.started_at_ms,
                duration_ms: time.elapsed.as_millis() as u64,
            })
            .await;
    }

    pub(super) async fn run_prepared_builtin(
        &mut self,
        name: &str,
        input: &Value,
        id: &str,
        approved: bool,
    ) -> ((Value, String, bool), BodyTime) {
        let cwd = self.get_workspace_cwd().to_owned();
        let (result, elapsed) = if self.can_bridge_files(name, input) {
            timed(Box::pin(self.run_file_shell(input, id, &cwd, approved))).await
        } else {
            timed(self.run_builtin(name, input, id, &cwd, approved)).await
        };
        let (output, failed) = self.finish_builtin(name, input, id, result);
        ((input.clone(), output, failed), elapsed)
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    pub(super) async fn execute_toolscript_tool(&mut self, input: &Value, id: &str) -> (Value, String, bool) {
        self.run_toolscript_here(input, id).await
    }

    /// Runs the script in this process and waits for it, where a job of its
    /// own cannot be started.
    async fn run_toolscript_here(&mut self, input: &Value, id: &str) -> (Value, String, bool) {
        let failed = |message: String| (input.clone(), message, true);
        let source = input["source"].as_str().unwrap_or_default();
        if source.trim().is_empty() {
            return failed("ToolScript source is required.".into());
        }
        if source.len() > 64 * 1024 {
            return failed("ToolScript source exceeds the 64 KiB limit.".into());
        }
        let args = input.get("args").cloned().unwrap_or(Value::Null);
        let cancellation = crate::toolscript::Cancellation::new();
        match self.run_toolscript(source, &args, id, &cancellation).await {
            Ok(outcome) => (
                input.clone(),
                json!({
                    "status": "completed",
                    "value": outcome.value,
                    "logs": outcome.logs,
                    "calls_started": outcome.calls_started,
                    "calls_succeeded": outcome.calls_succeeded,
                    "calls_failed": outcome.calls_failed,
                })
                .to_string(),
                false,
            ),
            Err(error) => failed(format!("ToolScript failed: {error:#}")),
        }
    }

    /// Runs one ToolScript job through its durable owner.
    ///
    /// A background call returns the task id after admission. A foreground call
    /// waits a bounded time for the result without ever cancelling the script;
    /// if the wait elapses it returns the running task id instead.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub(super) async fn execute_toolscript_tool(&mut self, input: &Value, id: &str) -> (Value, String, bool) {
        if crate::subprocess::off() {
            return self.run_toolscript_here(input, id).await;
        }
        let failed = |message: String| (input.clone(), message, true);
        let Some(root) = self
            .search_config_path
            .as_deref()
            .and_then(crate::data_layout::data_root_of)
            .map(std::path::Path::to_path_buf)
        else {
            return failed("ToolScript needs an interactive session data directory.".into());
        };
        let Some(session) = self.conv_id.clone() else {
            return failed("ToolScript needs a session.".into());
        };
        let source = input["source"].as_str().unwrap_or_default();
        if source.trim().is_empty() {
            return failed("ToolScript source is required.".into());
        }
        if source.len() > 64 * 1024 {
            return failed("ToolScript source exceeds the 64 KiB limit.".into());
        }
        let time_limit_ms = match crate::tools::toolscript::time_limit_ms(input) {
            Ok(limit) => limit,
            Err(error) => return failed(error.to_string()),
        };
        let background = input["run_in_background"] == true;
        let mode = self
            .permission_manager
            .as_ref()
            .map(|manager| manager.get_mode())
            .unwrap_or(crate::permissions::PermissionMode::AskPermissions);
        let spec = crate::native_engine::toolscript_job::JobSpec {
            history: self
                .executor_history
                .as_ref()
                .and_then(ExecutorHistory::address),
            id: String::new(),
            session: session.clone(),
            workspace: self.workspace_cwd.clone(),
            assistant_id: self.parent_message_id.clone(),
            parent_tool_use_id: id.to_owned(),
            provider_id: self.provider.provider.id.clone(),
            model: self.provider.model.id.clone(),
            source: source.to_owned(),
            args: input.get("args").cloned().unwrap_or(Value::Null),
            data_dir: root.to_string_lossy().into_owned(),
            settings_path: self
                .search_config_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            loaded_tools: self.loaded_tools.iter().cloned().collect(),
            edit_tool_profile: self.edit_tool_profile,
            reasoning: self.reasoning_mode.clone(),
            permission_mode: crate::services::session_permission_mode::name(mode).to_owned(),
            full_access: self
                .permission_manager
                .as_ref()
                .is_some_and(|manager| manager.full_access_available()),
            directories: self.allowed_directories.clone(),
            member_launch_rules: self
                .member_router
                .as_ref()
                .and(self.permission_manager.as_ref())
                .map(|m| m.launch_rules(&session))
                .unwrap_or_default(),
            allowed_tools: self.allowed_tools.clone(),
            exposed_tools: self
                .exposed_tools
                .as_ref()
                .map(|names| names.iter().cloned().collect()),
            source_sha256: ring::digest::digest(&ring::digest::SHA256, source.as_bytes())
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            // Foreground and background jobs share this owning frontend.
            interactive: self.permission_host_available,
            time_limit_ms,
        };
        let mut start = match crate::native_engine::toolscript_job::start_bound_job(
            &root,
            spec,
            Some(&self.provider),
        )
        .await
        {
            Ok(start) => start,
            Err(error) => return failed(format!("ToolScript could not start: {error:#}")),
        };
        self.turn_writes.follow_job(&start.directory);
        if let Some(lease) = start.approval_host.take() {
            self.start_toolscript_approval_host(&start.directory, id, lease);
        }
        let subject = input["description"].as_str().unwrap_or("ToolScript");
        if background {
            crate::native_engine::toolscript_job::notify_when_finished(&start.directory, subject);
            return (
                input.clone(),
                json!({
                    "task_id": start.id,
                    "status": "running",
                    "message": "ToolScript is running in the background. Continue other work or end your turn; completion will notify you. TaskGet reads paged output; TaskStop stops it.",
                })
                .to_string(),
                false,
            );
        }
        let deadline =
            tokio::time::Instant::now() + crate::native_engine::toolscript_job::FOREGROUND_WAIT;
        loop {
            let state = match crate::native_engine::toolscript_job::state(&start.directory) {
                Ok(state) => state,
                Err(error) => return failed(format!("ToolScript state is unreadable: {error:#}")),
            };
            if state.is_terminal() {
                let value = crate::native_engine::toolscript_job::terminal_output(
                    &start.directory,
                    &start.id,
                );
                return (
                    input.clone(),
                    serde_json::to_string(&value).unwrap_or_default(),
                    state.status != "completed",
                );
            }
            // A foreground response wait is not an approval timeout. Keep
            // its owning turn alive while the ordinary approval is pending.
            if tokio::time::Instant::now() >= deadline
                && !toolscript_approval::has_pending_request(&start.directory)
            {
                crate::native_engine::toolscript_job::notify_when_finished(
                    &start.directory,
                    subject,
                );
                return (
                    input.clone(),
                    json!({
                        "task_id": start.id,
                        "status": state.status,
                        "message": "ToolScript is still running; completion will notify you. TaskGet reads paged output; TaskStop stops it.",
                    })
                    .to_string(),
                    false,
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Whether a call only reads, so it may run alongside neighbouring calls.
    pub(super) fn is_concurrency_safe(&self, name: &str, input: &Value) -> bool {
        match name {
            // A batch can ask between entries (including HTTPS domain rules).
            // Isolate such calls; approved pages still overlap internally.
            "WebFetch" => !is_http_fetch_input(input) && !self.batch_may_prompt(input),
            "Read" | "Glob" | "Grep" | "ListDir" | "WebSearch" | "ToolLoad" => true,
            "Codex" | "ClaudeCode" | "DeepSeekCode" => {
                input["mode"].as_str().is_none_or(|mode| mode == "read-only")
            }
            "Bash" => {
                !self.skill_shell_active
                    && !self.can_bridge_files(name, input)
                    && input["run_in_background"] != true
                    && input["command"]
                        .as_str()
                        .is_some_and(crate::permissions::shell_read_only::is_read_only)
                    && !self.sandbox_may_ask()
            }
            _ => false,
        }
    }

    /// Session incarnation, not the process or workspace, owns the retry.
    fn rejected_store(&self) -> Option<std::path::PathBuf> {
        let root = crate::data_layout::data_root_of(self.search_config_path.as_deref()?)?;
        let address = self.executor_history.as_ref().and_then(|h| h.address());
        let key = serde_json::to_vec(&(self.conv_id.as_deref()?, address)).ok()?;
        Some(
            root.join("cache/rejected-patches")
                .join(crate::ocr::sha256_hex(&key)),
        )
    }

    pub(in crate::native_engine) fn expand_patch(&self, input: &Value) -> Option<Value> {
        self.file_state
            .whole_patch(input, self.rejected_store().as_deref())
    }

    /// PreToolUse hooks and every permission check, in call order. A call that
    /// is not a plain builtin finishes here.
    pub(super) async fn prepare_tool_call(&mut self, name: &str, input: &Value, id: &str) -> PreparedCall {
        self.prepare_tool_call_with(name, input, id, id).await
    }

    pub(super) async fn prepare_tool_call_with(
        &mut self,
        name: &str,
        input: &Value,
        id: &str,
        provider_id: &str,
    ) -> PreparedCall {
        let finished = |input: Value, output: String| PreparedCall {
            pre_contexts: None,
            step: CallStep::Finished((input, output, true)),
            inline_duration: BodyTime::none(),
        };
        // The retired duplicate plan entry fails before hooks, permission
        // prompts or dispatch, even if stale settings still enable it.
        if name == "plan_mode" {
            return finished(input.clone(), "Unknown tool: plan_mode".into());
        }
        if !input.is_object() {
            return finished(input.clone(), format!("Invalid {name} arguments: expected a complete JSON object; resend the call with all required fields. Tool was not executed."));
        }
        let whole = (name == "ApplyPatch").then(|| self.expand_patch(input)).flatten();
        let input = whole.as_ref().unwrap_or(input);
        if let Some(violation) = self.loading_violation(name) {
            // Hidden Super schemas must still report the common hard gate.
            // Loaded tools keep their ordinary input-rewriting hook order.
            if let Some(reason) = self.super_agent_hard_denial(name, input) {
                return finished(input.clone(), Self::denial_text(&reason));
            }
            return finished(input.clone(), violation);
        }
        if let Err(error) = self.refresh_member_policy() {
            return finished(input.clone(), format!("Permission denied: {error:#}"));
        }
        self.sync_parent_permission_mode();
        if let Some(cwd) = &self.fallback_cwd {
            if !crate::tools::is_shell_cwd_allowed(std::path::Path::new(cwd), &self.workspace_cwd) {
                return finished(input.clone(), format!(
                    "The fallback directory {cwd} is outside the session's allowed directories. Tool not executed."
                ));
            }
        }
        self.mcp_outputs.remove(id);
        if let Err(error) = self.ensure_permission_continuation() {
            return finished(input.clone(), error.to_string());
        }
        if self.pending_plan_reset.is_some() {
            return finished(input.clone(), "Tool skipped: the user cleared planning context. Request it again from the approved implementation context.".into());
        }
        if name == "Bash" && input.get("commands").is_some() {
            let (result, inline_duration) = timed(Box::pin(self.bash_commands(input, id))).await;
            return PreparedCall {
                pre_contexts: None,
                step: CallStep::Finished(result.unwrap_or_else(|e| {
                    (input.clone(), format!("Invalid Bash commands: {e:#}"), true)
                })),
                inline_duration,
            };
        }
        use crate::services::tool_hooks::HookEvent;
        let Some(hooks) = self.hooks.clone() else {
            let mut start = None;
            let step =
                Box::pin(self.dispatch_tool_call(name, input, id, provider_id, &mut start)).await;
            return PreparedCall {
                pre_contexts: None,
                step,
                inline_duration: start.map_or_else(BodyTime::none, BodyTime::since),
            };
        };
        let session = self.conv_id.clone().unwrap_or_else(|| "unknown".into());
        let pre = match hooks
            .run(
                HookEvent::PreToolUse,
                &session,
                json!({"tool_name":name,"tool_input":input,"tool_use_id":id}),
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                return finished(
                    input.clone(),
                    format!("PreToolUse hook failed; tool not executed: {error:#}"),
                )
            }
        };
        if pre.blocked {
            return finished(
                input.clone(),
                format!("PreToolUse hook blocked tool: {}", pre.reason),
            );
        }
        let mut input = pre.updated_input.unwrap_or_else(|| input.clone());
        if pre.ask_permission
            && !self.permission_manager.as_ref().is_some_and(|manager| {
                manager.get_mode() == crate::permissions::PermissionMode::BypassPermissions
            })
        {
            if self.permission_manager.as_ref().is_some_and(|manager| {
                manager.get_mode() == crate::permissions::PermissionMode::DontAsk
            }) {
                return finished(
                    input,
                    "dontAsk mode: hook requested permission; tool was not executed".into(),
                );
            }
            let hook_decision = self
                .permission_manager
                .as_ref()
                .map(|pm| self.evaluate_tool_input(pm, name, &input).result)
                .unwrap_or(PermissionResult::Granted);
            if let PermissionResult::Denied(reason) = hook_decision {
                return finished(input, Self::denial_text(&reason));
            }
            input = match self.request_hook_approval_with(name, &input, id).await {
                Ok(actual) => actual,
                Err(error) => {
                    return finished(input, format!("Hook requested permission: {error:#}"))
                }
            };
            self.approved_call = Some(tool_approval::ExactApproval {
                tool: name.into(),
                input: input.clone(),
                id: id.into(),
                pre_tool_hook: false,
            });
        }
        if pre.allow_permission
            && !pre.ask_permission
            && !matches!(
                name,
                "AskUserQuestion" | "AskUser" | "EnterPlanMode" | "ExitPlanMode"
            )
        {
            let can_replace_prompt = self.permission_manager.as_ref().is_none_or(|manager| {
                let decision = self.evaluate_tool_input(manager, name, &input);
                decision.origin == crate::permissions::DecisionOrigin::DefaultPrompt
                    || matches!(decision.result, PermissionResult::Granted)
            });
            if can_replace_prompt {
                if let Err(error) = self.validate_approved_input_for(name, &input, true).await {
                    return finished(input, format!("PreToolUse allow rejected: {error:#}"));
                }
                self.approved_call = Some(tool_approval::ExactApproval {
                    tool: name.into(),
                    input: input.clone(),
                    id: id.into(),
                    pre_tool_hook: true,
                });
            }
        }
        // Updated arguments pass through the complete normal permission path.
        let mut start = None;
        let step =
            Box::pin(self.dispatch_tool_call(name, &input, id, provider_id, &mut start)).await;
        let inline_duration = start.map_or_else(BodyTime::none, BodyTime::since);
        self.approved_call = None;
        for warning in pre.warnings {
            tracing::warn!("PreToolUse hook: {warning}");
        }
        let pre_contexts = pre
            .additional_context
            .into_iter()
            .map(|context| format!("PreToolUse context: {context}"))
            .collect();
        PreparedCall {
            pre_contexts: Some(pre_contexts),
            step,
            inline_duration,
        }
    }

    /// PostToolUse hooks for a call that went through `prepare_tool_call`.
    pub(super) async fn complete_tool_call(
        &mut self,
        name: &str,
        id: &str,
        pre_contexts: Option<Vec<String>>,
        ran: (Value, String, bool),
    ) -> (Value, String, bool) {
        self.complete_tool_call_with(name, id, pre_contexts, ran)
            .await
    }

    pub(super) async fn complete_tool_call_with(
        &mut self,
        name: &str,
        id: &str,
        pre_contexts: Option<Vec<String>>,
        ran: (Value, String, bool),
    ) -> (Value, String, bool) {
        use crate::services::tool_hooks::HookEvent;
        let (Some(mut contexts), Some(hooks)) = (pre_contexts, self.hooks.clone()) else {
            self.record_codegraph_result(name, &ran.0, &ran.1, ran.2);
            return ran;
        };
        let session = self.conv_id.clone().unwrap_or_else(|| "unknown".into());
        let (actual, mut output, mut failed) = ran;
        let mut mcp_output = self.mcp_outputs.remove(id);
        if mcp_output.is_none() {
            for context in contexts.drain(..) {
                output.push('\n');
                output.push_str(&context);
            }
        }
        let event = if failed {
            HookEvent::PostToolUseFailure
        } else {
            HookEvent::PostToolUse
        };
        let mut payload = json!({"tool_name":name,"tool_input":actual,"tool_use_id":id});
        if failed {
            payload["error"] = json!(output);
            payload["is_interrupt"] = json!(false);
        } else {
            payload["tool_response"] = mcp_output
                .as_ref()
                .map(|value| value.content.clone())
                .unwrap_or_else(|| json!(output));
        }
        match hooks.run(event, &session, payload).await {
            Ok(post) => {
                if !failed {
                    if let (Some(content), Some(replacement)) =
                        (&mut mcp_output, &post.updated_mcp_tool_output)
                    {
                        content.replace(replacement);
                    }
                }
                for context in post.additional_context {
                    contexts.push(format!("{event:?} context: {context}"));
                }
                for warning in post.warnings {
                    tracing::warn!("{event:?} hook: {warning}");
                }
                if post.blocked {
                    contexts.push(format!(
                        "{event:?} hook requires attention: {}",
                        post.reason
                    ));
                    failed = true;
                }
            }
            Err(error) => {
                contexts.push(format!("{event:?} hook failed: {error:#}"));
                failed = true;
            }
        }
        if let Some(mut content) = mcp_output {
            for context in contexts {
                content.append_context(&context);
            }
            output = content.display();
            self.mcp_outputs.insert(id.to_owned(), content);
        } else {
            for context in contexts {
                output.push('\n');
                output.push_str(&context);
            }
        }
        self.record_codegraph_result(name, &actual, &output, failed);
        (actual, output, failed)
    }

    fn record_tool_usage(&self, tool_name: &str) {
        if let Some(tools) = &self.learning_tools {
            if let Ok(mut tools) = tools.lock() {
                if tools.len() < 256 {
                    tools.push(tool_name.to_string());
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn retained_tool_output(&self, tool_name: &str, output: &str) -> String {
        self.retained_tool_output_for_id(tool_name, output, None)
    }

    #[cfg(test)]
    pub(super) fn retained_tool_output_for_id(&self, name: &str, raw: &str, id: Option<&str>) -> String {
        self.unsaved_override(name, raw, id)
            .unwrap_or_else(|| self.ordinary_preview(name, raw, id))
    }

    pub(super) fn summary_enabled(&self, root: Option<&std::path::Path>) -> bool {
        crate::config::command_output::enabled(root, std::path::Path::new(self.get_workspace_cwd()))
    }

    fn unsaved_override(&self, name: &str, raw: &str, id: Option<&str>) -> Option<String> {
        let root = self
            .search_config_path
            .as_deref()
            .and_then(crate::data_layout::data_root_of);
        crate::db::model_results::result_override(
            name,
            raw,
            root,
            self.conv_id.as_deref().unwrap_or_default(),
            id,
            std::path::Path::new(self.get_workspace_cwd()),
        )
        .map(|v| v.text)
    }

    pub(super) fn ordinary_preview(&self, name: &str, raw: &str, id: Option<&str>) -> String {
        model_output::ordinary_preview(
            name,
            raw,
            id,
            self.search_config_path
                .as_deref()
                .and_then(crate::data_layout::data_root_of),
            std::path::Path::new(self.get_workspace_cwd()),
        )
    }

    pub(super) fn completed_model_text(
        &mut self,
        call: &PendingToolCall,
        input: &Value,
        output: &str,
        failed: bool,
    ) -> Result<String> {
        self.record_tool_usage(&call.name);
        let compact = self.compact_result(call, input, output, failed);
        let cwd = std::path::Path::new(self.get_workspace_cwd());
        let pinned = compact.is_some();
        let preview =
            compact.unwrap_or_else(|| self.ordinary_preview(&call.name, output, Some(&call.id)));
        let view = if let (Some(history), Some(message)) = (
            self.session_search_storage(),
            self.parent_message_id.as_deref(),
        ) {
            history.complete_model_result(
                message, &call.id, &call.name, input, output, failed, &preview, cwd, pinned,
            )?
        } else {
            self.unsaved_override(&call.name, output, Some(&call.id))
        };
        let text = if let Some(text) = view.or_else(|| pinned.then(|| preview.clone())) {
            self.projected_results
                .record(&call.provider_id, &Value::String(text.clone()));
            text
        } else {
            preview
        };
        if !failed && is_foreground_bash_call(&call.name, input) && text.contains("**Source Code**")
        {
            if let Some(command) = input["command"].as_str() {
                let raw = serde_json::from_str::<Value>(output).ok();
                let dir = raw
                    .as_ref()
                    .and_then(|v| v["cwd"].as_str().or_else(|| v["start_cwd"].as_str()))
                    .map(str::to_owned)
                    .unwrap_or_else(|| self.shell_result_cwd());
                if let Some(project) =
                    codegraph_explore_project(command, std::path::Path::new(&dir))
                {
                    self.record_codegraph_view(&project, &text);
                }
            }
        }
        Ok(text)
    }

    pub(super) fn finish_mcp_output(
        &mut self,
        id: &str,
        name: &str,
        input: &Value,
        display: &str,
        failed: bool,
        content: Option<McpOutput>,
    ) -> Result<Option<McpOutput>> {
        let Some(mut content) = content else {
            return Ok(None);
        };
        let mut model = content.content.clone();
        if project_result_content(
            name,
            &mut model,
            self.search_config_path
                .as_deref()
                .and_then(crate::data_layout::data_root_of),
            self.conv_id.as_deref().unwrap_or_default(),
        ) {
            self.record_tool_usage(name);
            content.model_content = Some(model.clone());
        } else if !content.has_images() {
            self.record_tool_usage(name);
            self.retain_content(name, &mut model);
        }
        if let Some(history) = self.session_search_storage() {
            let started = std::time::Instant::now();
            if self.parent_message_id.is_none() {
                if let ExecutorHistory::Session(session) = &history {
                    self.parent_message_id = Some(session.write(|w| w.append("assistant", ""))?);
                }
            }
            history
                .save_mcp(
                    self.parent_message_id.as_deref(),
                    id,
                    &content,
                    display,
                    failed,
                )
                .map_err(|error| {
                    crate::db::write_boundary_context(
                        "save MCP tool output",
                        history.id(),
                        started,
                        error,
                    )
                })?;
        }
        content.content = model;
        if !failed && name == "mcp__codegraph__codegraph_explore" {
            let project = std::path::Path::new(&self.workspace_cwd)
                .join(input["projectPath"].as_str().unwrap_or(""));
            self.record_codegraph_view(&project, &content.openai_text());
        }
        Ok(Some(content))
    }

    /// Records files the model has seen and turns Read images into model image content.
    pub(super) fn finish_builtin(
        &mut self,
        tool_name: &str,
        tool_input: &Value,
        tool_use_id: &str,
        result: Result<Value>,
    ) -> (String, bool) {
        // Classify the actual body result before formatting, spill or post-tool hooks.
        let cwd = self.recovery_cwd(tool_name, tool_input);
        let fault = self.recovery.observe(tool_name, tool_input, &cwd, &result);
        self.record_launched_browser(tool_name, tool_input, &result);
        let succeeded = result.as_ref().is_ok_and(|value| value["success"] != false);
        self.deploy_record.observe(tool_name, tool_input, succeeded);
        self.remind_vault_guide(tool_name, tool_input);
        if tool_name == "ApplyPatch" {
            // A patch that failed arrives as an error with the result as text.
            let failure = result.as_ref().err().map(ToString::to_string);
            let failure = failure.and_then(|text| serde_json::from_str(&text).ok());
            let store = self.rejected_store();
            self.file_state.record_patch(tool_input, &failure.unwrap_or(Value::Null), store.as_deref());
        }
        let mut value = match result {
            Ok(value) => value,
            Err(error) => {
                // Browser recovery adds guidance above the adapter's already
                // sanitized failure. Keep the original step and reason too.
                let error = if tool_name == "Browser" && error.is::<recovery::Fault>() {
                    format!("{error:#}")
                } else {
                    error.to_string()
                };
                let mut output = match fault {
                    Some(fault) => format!("Error: [{}] {error}", fault.code()),
                    None => format!("Error: {error}"),
                };
                if tool_name == "Bash" {
                    crate::tools::login_links::scrub(&mut output);
                    self.bash_coaching.append_missing_command_notice(
                        &error,
                        tool_input["command"].as_str().unwrap_or_default(),
                        self.file_state.session.as_ref(),
                        &mut output,
                    );
                }
                return (output, true);
            }
        };
        if tool_name == "Bash" {
            // Only successful foreground output of a direct call can mint a short-lived
            // ticket. Redact errors, stderr and other copies without one.
            if succeeded
                && is_foreground_bash_call(tool_name, tool_input)
                && tool_input["interaction"].is_null()
                && value["backgrounded"] != true
                && value["stdout_truncated"] != true
                && value["exit_code"] == 0
                && self.may_open_login_link(Some(tool_use_id))
            {
                if let Some(Value::String(stdout)) = value.get_mut("stdout") {
                    self.login_links.protect(stdout);
                }
            }
            crate::tools::login_links::scrub_value(&mut value);
            self.bash_coaching.observe_compound_result(
                tool_input["command"].as_str().unwrap_or_default(),
                &value,
            );
        }
        let root = self.tool_root().to_owned();
        self.turn_writes
            .observe_receipt(tool_name, tool_input, &value, &root);
        if tool_name == "Browser" {
            if let Value::String(text) = value {
                return (text, false);
            }
        }
        if matches!(
            tool_name,
            "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit"
        ) {
            if tool_name == "Read" {
                self.file_state.views.annotate(
                    std::path::Path::new(&self.workspace_cwd),
                    tool_input,
                    &mut value,
                );
            }
            if tool_name == "Read" && tool_input.get("files").is_some_and(Value::is_array) {
                if self.file_state.session.is_none() {
                    if let Some(entries) = value.get("files").and_then(Value::as_array) {
                        for (index, entry) in entries.iter().enumerate() {
                            if entry["ok"].as_bool() == Some(true)
                                && tool_input["files"][index].get("select").is_none()
                            {
                                if let Some(file_path) = entry["file_path"].as_str() {
                                    self.record_seen_file(file_path);
                                }
                            }
                        }
                    }
                }
            } else if let Some(file_path) = tool_input["file_path"]
                .as_str()
                .or_else(|| tool_input["notebook_path"].as_str())
            {
                if tool_name == "Read"
                    && self.file_state.session.is_none()
                    && tool_input.get("select").is_none()
                {
                    self.record_seen_file(file_path);
                }
                if tool_name != "Read" {
                    if !self.record_installed_file(file_path, &value["file_change"]) {
                        note_unknown_rest(&mut value);
                    }
                    self.forget_codegraph_view(file_path);
                }
            }
        } else if tool_name == "ApplyPatch" && value["success"].as_bool() == Some(true) {
            let mut known = true;
            if let Some(applied) = value.get("applied").and_then(Value::as_array) {
                for entry in applied {
                    for path in [entry["path"].as_str(), entry["destination"].as_str()]
                        .into_iter()
                        .flatten()
                    {
                        self.forget_codegraph_view(path);
                    }
                    if entry["action"].as_str() == Some("deleted") {
                        continue;
                    }
                    if let Some(path) = entry["destination"]
                        .as_str()
                        .or_else(|| entry["path"].as_str())
                    {
                        known &= self.record_installed_file(path, entry);
                    }
                }
            }
            if !known {
                note_unknown_rest(&mut value);
            }
        }
        match take_read_image(tool_name, &mut value) {
            Some(Ok((text, content))) => {
                self.mcp_outputs.insert(tool_use_id.to_owned(), content);
                return (text, false);
            }
            Some(Err(error)) => return (error, true),
            None => {}
        }
        (
            serde_json::to_string_pretty(&value).unwrap_or_default(),
            false,
        )
    }
}
