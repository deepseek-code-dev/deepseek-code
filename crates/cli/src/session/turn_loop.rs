use super::*;

impl Session {
    pub(crate) async fn turn(
        &self,
        cli: &Cli,
        prompt: &str,
        input: &mut Option<TerminalInput>,
        origin: TurnOrigin<'_>,
    ) -> Result<()> {
        self.ensure_writable_workspace("the prompt")?;
        // Verify session credentials before opening a turn timer or persisting
        // the user prompt into session.db so a rejected launch leaves no orphan
        // user row behind.
        if !self.auto_route || self.binding_state().observation_only {
            self.selected_provider().await?.ensure_current()?;
        }
        // A new user prompt owns new run budgets; queued notification
        // turns run from `dispatch_input` and keep counting against this run.
        self.begin_run();
        self.apply_settings_permissions(cli)?;
        // Idle callers must check the resume gate before submitting a turn.
        self.allow_automatic_wake();
        // Attach @-mentioned files once, in the frontend; a worker receives the
        // expanded prompt and must not attach them again.
        let frontend =
            std::env::var_os(deepseek_code_core::services::background_sessions::CONTROL_ENV)
                .is_none();
        let mentioned = if frontend && self.sdk_content.is_none() {
            crate::mentions::expand(&self.workspace, prompt).await
        } else {
            None
        };
        let prompt = mentioned.as_deref().unwrap_or(prompt);
        if frontend {
            crate::extended_commands::record_branch(self);
        }
        // Frontends record original human input before skill expansion/worker handoff.
        // A worker receives synthesized context and must never re-label it as user intent.
        if let (true, TurnOrigin::User(raw)) = (frontend, origin.source()) {
            // A prompt from the command line was not typed at the prompt.
            if input.is_some() && !crate::terminal::sent_lines().iter().any(|line| line == raw) {
                crate::terminal::remember_line(raw);
            }
            // A stale claim must not grant authority. Record the original input
            // with the message, or after accepting an executable skill below.
            if !origin.has_app_claim() {
                deepseek_code_core::services::permission_authority::record_user(
                    &self.store.db,
                    &self.id,
                    self.sdk_content.as_ref().unwrap_or(&json!(raw)),
                )?;
            }
        }
        // Keep engine/goal futures out of the outer host stack. Debug builds on
        // Windows otherwise exhaust the process stack before a worker can run.
        if self.sdk_content.is_some() {
            return Box::pin(self.run_turn_origin(cli, prompt, input, origin, true)).await;
        }
        let hook_session = self.id.clone();
        let hook_interactive = input.is_some() && cli.output_format == OutputFormat::Text;
        let mut accepted_skill = None;
        let prepared = if matches!(origin.source(), TurnOrigin::Alias(_)) {
            crate::skill_commands::PreparedInvocation::NotHandled
        } else {
            let accept = || -> Result<()> {
                if let TurnOrigin::App(source, identity) = origin {
                    let shard = self.selected_session()?;
                    shard.accept_app_command(identity)?;
                    if let (true, TurnOrigin::User(raw)) =
                        (frontend && origin.has_app_claim(), *source)
                    {
                        deepseek_code_core::services::permission_authority::record_user(
                            &shard,
                            &self.id,
                            &json!(raw),
                        )?;
                    }
                    // An inline shell skill still gets a user row after expansion.
                    let mut accepted = identity.clone();
                    accepted["claim"] = Value::Null;
                    accepted_skill = Some(accepted);
                }
                Ok(())
            };
            tokio::select! {
                prepared = crate::hook_progress::during(&hook_session, hook_interactive, crate::skill_commands::prepare_invocation(cli, self, prompt, input, accept)) => prepared?,
                _ = crate::signals::interrupted() => bail!("Skill invocation cancelled"),
            }
        };
        let origin = match (origin, &accepted_skill) {
            (TurnOrigin::App(source, _), Some(identity)) => TurnOrigin::App(source, identity),
            _ => origin,
        };
        let expanded;
        let prompt = match prepared {
            crate::skill_commands::PreparedInvocation::NotHandled => prompt,
            crate::skill_commands::PreparedInvocation::Inline(value) => {
                expanded = value;
                expanded.as_str()
            }
            crate::skill_commands::PreparedInvocation::Background(job) => {
                return crate::skill_commands::finish_background(cli, self, job, input).await;
            }
        };
        crate::session_commands::migrate_goal(self)?;
        // `dcl app-server` already stored the goal this turn works on. Taking it
        // up again here would undo a pause that came in meanwhile, and reset the
        // count that ends a goal making no progress.
        if !self.goal_turn.swap(false, std::sync::atomic::Ordering::Relaxed)
            && !matches!(origin.source(), TurnOrigin::GoalContinuation)
        {
            deepseek_code_core::services::session_goals::begin_input(&self.store.db, &self.id)?;
        }
        if self.uses_worker() {
            return crate::worker_frontend::turn(cli, self, prompt, input, origin, None).await;
        }
        Box::pin(self.run_goal_turns(cli, prompt, input, origin, None)).await
    }

    pub(super) async fn run_goal_turns(
        &self,
        cli: &Cli,
        prompt: &str,
        input: &mut Option<TerminalInput>,
        mut origin: TurnOrigin<'_>,
        mut queued: Option<&deepseek_code_core::services::input_queue::QueueItem>,
    ) -> Result<()> {
        let mut next = prompt.to_owned();
        loop {
            let goal =
                deepseek_code_core::services::session_goals::active(&self.store.db, &self.id)?;
            if matches!(origin.source(), TurnOrigin::GoalContinuation)
                && !goal.as_ref().is_some_and(|g| g.state == "active")
            {
                break;
            }
            if let Some(goal) = &goal {
                let spent = goal.model_requests.saturating_sub(goal.run_start_requests);
                let turns = goal.turns.saturating_sub(goal.run_start_turns);
                let limit = if cli.max_turns.is_some_and(|limit| turns >= u64::from(limit)) {
                    Some(crate::background_commands::TURN_LIMIT)
                } else if cli.max_requests.is_some_and(|limit| spent >= u64::from(limit)) {
                    Some(crate::background_commands::REQUEST_LIMIT)
                } else {
                    self.run_limit(cli)
                };
                if let Some(limit) = limit {
                    deepseek_code_core::services::session_goals::pause(
                        &self.store.db,
                        &self.id,
                        &goal.id,
                        limit,
                    )?;
                    crate::session_commands::goal_notice(&format!(
                        "Goal paused: {}. Send a message to continue.",
                        limit.to_lowercase()
                    ));
                    break;
                }
            }
            let result = async {
                if let Some(item) = queued.take() {
                    Box::pin(self.run_queued_once(cli, item, input, &next)).await?;
                } else {
                    Box::pin(self.run_turn_origin(cli, &next, input, origin, true)).await?;
                }
                if (input.is_none() || cli.output_format != OutputFormat::Text)
                    && std::env::var_os(
                        deepseek_code_core::services::background_sessions::CONTROL_ENV,
                    )
                    .is_none()
                {
                    return Ok::<Option<String>, anyhow::Error>(None);
                }
                Box::pin(self.next_goal_turn()).await
            }
            .await;
            match result {
                Ok(Some(followup)) => {
                    next = followup;
                    origin = TurnOrigin::GoalContinuation;
                }
                Ok(None) => break,
                Err(error) => {
                    let discarded = deepseek_code_core::services::goal_proposals::discard(
                        &self.store.db,
                        &self.id,
                    );
                    if error.is::<crate::terminal_output::StdoutWriteFailed>() {
                        if let Some(goal) = goal {
                            let _ = deepseek_code_core::services::session_goals::pause(
                                &self.store.db,
                                &self.id,
                                &goal.id,
                                &error.to_string(),
                            );
                        }
                        return Err(error);
                    }
                    discarded?;
                    if let Some(goal) = goal {
                        let worker = std::env::var_os(
                            deepseek_code_core::services::background_sessions::CONTROL_ENV,
                        )
                        .is_some();
                        // With an unlocked Vault this terminal runs the turns
                        // itself, so its own keys must be able to end the delay.
                        let keys = match input.as_mut() {
                            Some(reader)
                                if !worker
                                    && crate::session_commands::retryable_goal_error(
                                        &error, true,
                                    ) =>
                            {
                                reader.watch_cancel_keeping_text().ok().flatten()
                            }
                            _ => None,
                        };
                        if crate::session_commands::retryable_goal_error(
                            &error,
                            worker || keys.is_some(),
                        ) {
                            if let Some(retry) =
                                deepseek_code_core::services::session_goals::arm_retry(
                                    &self.store.db,
                                    &self.id,
                                    &goal.id,
                                    &error.to_string(),
                                )?
                            {
                                let seconds = (retry.retry_after_ms.unwrap_or_default()
                                    - chrono::Utc::now().timestamp_millis())
                                .max(0)
                                    / 1000;
                                let hint = if keys.is_some() {
                                    "Press Esc to pause the goal; text you type is kept for the next prompt."
                                } else {
                                    "Send a message to retry now, or /goal clear to stop."
                                };
                                crate::session_commands::goal_notice(&format!("Goal still active: transient connection failure. Retrying in {seconds}s ({}/3). {hint}", retry.retry_attempts));
                                match crate::session_commands::wait_goal_retry(self, &goal.id, keys)
                                    .await
                                {
                                    Ok(true) => {
                                        origin = TurnOrigin::ErrorResume;
                                        next = format!("Resume unfinished work toward the explicitly authorized goal: {}. Review existing progress first and do not repeat completed operations. Stay within existing permissions.", goal.condition);
                                        continue;
                                    }
                                    Ok(false) => break,
                                    Err(cancelled) => {
                                        deepseek_code_core::services::session_goals::pause(
                                            &self.store.db,
                                            &self.id,
                                            &goal.id,
                                            &cancelled.to_string(),
                                        )?;
                                        crate::session_commands::goal_notice("Goal paused. Send a message to continue, or /goal clear to remove it.");
                                        return Err(cancelled);
                                    }
                                }
                            }
                        }
                        if deepseek_code_core::services::session_goals::pause(
                            &self.store.db,
                            &self.id,
                            &goal.id,
                            &error.to_string(),
                        )? {
                            crate::session_commands::goal_notice("Goal paused. Send a message to continue, or /goal clear to remove it.");
                        }
                    }
                    // A background worker hands its supervisor a sanitized
                    // failure so task state can explain the exit. The summary is
                    // built from the typed error, never from stdout/stderr.
                    if let Some(directory) = std::env::var_os(
                        deepseek_code_core::services::background_sessions::CONTROL_ENV,
                    ) {
                        let _ = deepseek_code_core::services::background_sessions::record_worker_failure(
                            std::path::Path::new(&directory),
                            &error,
                        );
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn restart_pending(&self) -> Result<bool> {
        Ok(self
            .selected_session()?
            .repository()
            .preference(deepseek_code_core::db::session_store::settings::RESTART_REQUEST)?
            .is_some())
    }

    pub(crate) async fn next_goal_turn(&self) -> Result<Option<String>> {
        // Only the interactive host consumes the request, after this job exits.
        if self.restart_pending()? {
            return Ok(None);
        }
        if let Some(kickoff) = deepseek_code_core::services::goal_proposals::activate(
            &self.store.db,
            &self.id,
            &self.paths.data_dir,
            &self.workspace,
            &self.permissions,
        )? {
            crate::session_commands::goal_notice("Approved session goal is now active.");
            return Ok(Some(kickoff));
        }
        crate::session_commands::goal_check(self).await
    }

    pub async fn wake_hooks(&self, cli: &Cli, input: &mut Option<TerminalInput>) -> Result<()> {
        self.ensure_writable_workspace("hook wakes")?;
        if self.uses_worker() {
            return crate::worker_frontend::turn(cli, self, "Async hook feedback", input, TurnOrigin::Generated, Some(crate::worker_frontend::WorkerInput::HookWake)).await;
        }
        Box::pin(self.run_turn_origin(cli, "", input, TurnOrigin::HookWake, true)).await
    }

    #[cfg(test)]
    pub(super) async fn run_turn(
        &self,
        cli: &Cli,
        prompt: &str,
        input: &mut Option<TerminalInput>,
        origin: TurnOrigin<'_>,
    ) -> Result<()> {
        self.run_turn_origin(cli, prompt, input, origin, true).await
    }

    pub(crate) async fn turn_initial_hook(
        &self,
        cli: &Cli,
        prompt: &str,
        input: &mut Option<TerminalInput>,
        publish: bool,
    ) -> Result<()> {
        self.ensure_writable_workspace("the initial hook turn")?;
        self.apply_settings_permissions(cli)?;
        if self.uses_worker() {
            return crate::worker_frontend::turn(cli, self, prompt, input, TurnOrigin::Generated, Some(crate::worker_frontend::WorkerInput::InitialHook { publish })).await;
        }
        self.run_turn_origin(cli, prompt, input, TurnOrigin::InitialHook, publish)
            .await
    }

    pub(super) fn sdk_interrupted(&self) -> bool {
        self.sdk_interrupt
            .as_ref()
            .is_some_and(|interrupt| *interrupt.borrow())
    }

    pub(crate) async fn sdk_cancelled(&self) {
        if let Some(mut interrupt) = self.sdk_interrupt.clone() {
            loop {
                if *interrupt.borrow_and_update() {
                    return;
                }
                if interrupt.changed().await.is_err() {
                    break;
                }
            }
        }
        std::future::pending::<()>().await;
    }

    pub(super) async fn sdk_cancellable<T>(
        &self,
        future: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        tokio::select! {
            biased;
            _ = self.sdk_cancelled() => bail!("Interrupted by SDK host"),
            result = future => result,
        }
    }

    pub(crate) async fn dispatch_input(&self,cli:&Cli,item:deepseek_code_core::services::input_queue::QueueItem,input:&mut Option<TerminalInput>)->Result<()> {
        self.apply_settings_permissions(cli)?;
        // Defensive re-check: the caller normally waits for an idle session,
        // but a race with another owner must not disappear into a raw lock
        // error or consume the queued item.
        if let Some(occupancy) = crate::worker_frontend::occupancy(self)? {
            anyhow::bail!(
                "{} The queued input was not submitted.",
                crate::worker_frontend::occupancy_message(self, &occupancy)
            );
        }
        if self.uses_worker() {
            let (prompt, _) = deepseek_code_core::db::message_repo::prepare_user_message(&item.content)?;
            return crate::worker_frontend::turn(cli, self, &prompt, input, TurnOrigin::Generated, Some(crate::worker_frontend::WorkerInput::Queued { request_id: item.request_id, revision: item.revision })).await;
        }
        self.execute_queued(cli, item, input).await
    }

    pub(crate) async fn execute_queued(&self, cli: &Cli, item: deepseek_code_core::services::input_queue::QueueItem, input: &mut Option<TerminalInput>) -> Result<()> {
        let (prompt, _) =
            deepseek_code_core::db::message_repo::prepare_user_message(&item.content)?;
        // `dcl sessions send` and input left over from a finished turn come this
        // way. Like typed input, they take up a paused goal again.
        let typed = item.prompt_origin == "typed";
        if typed {
            deepseek_code_core::services::session_goals::begin_input(&self.store.db, &self.id)?;
        }
        if (typed || item.prompt_origin == "task_notification")
            && deepseek_code_core::services::session_goals::active(&self.store.db, &self.id)?
                .is_some_and(|g| g.state == "active")
        {
            let origin = TurnOrigin::Queue(&item.prompt_origin, &item.content);
            return Box::pin(self.run_goal_turns(cli, &prompt, input, origin, Some(&item))).await;
        }
        self.run_queued_once(cli, &item, input, &prompt).await
    }

    pub(super) async fn run_queued_once(
        &self,
        cli: &Cli,
        item: &deepseek_code_core::services::input_queue::QueueItem,
        input: &mut Option<TerminalInput>,
        prompt: &str,
    ) -> Result<()> {
        let origin = TurnOrigin::Queue(&item.prompt_origin, &item.content);
        let mut completion = TurnCompletion {
            queued: Some(item),
            ..Default::default()
        };
        let result = self
            .run_and_finalize_turn(cli, prompt, input, origin, true, &mut completion)
            .await;
        match completion.stdout_failure {
            Some(failure) => Err(failure.into()),
            None => result,
        }
    }

    pub(super) async fn run_turn_origin(
        &self,
        cli: &Cli,
        prompt: &str,
        input: &mut Option<TerminalInput>,
        origin: TurnOrigin<'_>,
        publish: bool,
    ) -> Result<()> {
        let mut completion = TurnCompletion::default();
        let result = self
            .run_and_finalize_turn(cli, prompt, input, origin, publish, &mut completion)
            .await;
        match completion.stdout_failure {
            Some(failure) => Err(failure.into()),
            None => result,
        }
    }

    pub(super) async fn run_and_finalize_turn(
        &self,
        cli: &Cli,
        prompt: &str,
        input: &mut Option<TerminalInput>,
        origin: TurnOrigin<'_>,
        publish: bool,
        completion: &mut TurnCompletion<'_>,
    ) -> Result<()> {
        self.ensure_writable_workspace("the prompt")?;
        // Verify session credentials before opening a turn timer or persisting
        // the user prompt into session.db so a rejected launch leaves no orphan
        // user row behind.
        if !self.auto_route || self.binding_state().observation_only {
            self.selected_provider().await?.ensure_current()?;
        }
        // Own the session before the turn becomes visible, and keep that
        // ownership until the turn is persisted. The engine only borrows a clone
        // while it runs, so a terminal that resumes during compaction, hooks or
        // finalization cannot mistake the turn for an abandoned one.
        //
        // This is exclusive admission: a second top-level turn - from another
        // Session object, another thread or another process - is rejected here,
        // before any turn record, queued input or model request.
        let turn_lease = match self.store.db.executor_history(&self.id)?.execution_lease() {
            Ok(lease) => lease.map(std::sync::Arc::new),
            Err(error) => {
                // The raw OS lock error is diagnostic only. Report the owner in
                // the same actionable terms the REPL uses for an occupied
                // session, and never echo `lock acquisition failed` to the user.
                tracing::warn!("Session execution lease not acquired for {}: {error:#}", self.id);
                let message = match crate::worker_frontend::occupancy(self) {
                    Ok(Some(occupancy)) => {
                        crate::worker_frontend::occupancy_message(self, &occupancy)
                    }
                    _ => "A turn is still running in another process; observe it or wait for it to finish.".to_string(),
                };
                return Err(anyhow::anyhow!(
                    "{message} The current prompt was not submitted."
                ));
            }
        };
        if let Some(lease) = &turn_lease {
            if self.permissions.has_router_policy(&self.id) {
                let shard = self.selected_session()?;
                self.publish_router_permissions(&shard, lease)?;
            }
        }
        {
            let _mcp_init = self.mcp_gate.lock().await;
            self.ensure_mcp().await?;
        }
        self.run_turns
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut turn = match &completion.queued {
            Some(item) => self.store.db.start_desktop_input(&self.id,turn_lease.clone().context("Missing queue execution lease")?,item)?,
            None=>self.store.db.start_turn_timer(&self.id)?,
        };
        deepseek_code_core::services::background_sessions::bind_report_turn(
            &self.paths.data_dir,
            &self.id,
            &turn.record().turn_id,
        )?;
        let compaction_gate = Default::default();
        let sdk_usage_format = self
            .binding
            .resolve(None)
            .map(|provider| provider.sdk_usage_format());
        let mut recovery_requests = Vec::new();
        let mut result = async {
            let first = self.run_timed_turn(cli, prompt, input, origin, publish, &mut turn, completion, turn_lease.clone(), &compaction_gate).await;
            match first {
                Err(error) if completion.stdout_failure.is_none() && !matches!(origin, TurnOrigin::HookWake | TurnOrigin::InitialHook) && deepseek_code_core::performance::is_context_overflow(&error) => {
                    recovery_requests.extend(completion.requests.iter().cloned());
                    if let Err(log_error) = crate::request_attempts::record(&self.paths.data_dir, &self.id, &json!({
                        "type":"request_turn_attempt_end", "turnId":turn.record().turn_id,
                        "outcome":"failed", "failure":completion.failure, "diagnostic":error.to_string(),
                        "timestampMs":chrono::Utc::now().timestamp_millis(),
                    })) {
                        crate::compaction::notice(&format!("Could not save request attempt log: {log_error}"));
                    }
                    // Recovery errors must reach the same finalization as requests.
                    let local_estimate = format!("{error:#}").contains("exceeds the configured context window");
                    match crate::session_commands::reactive_compact(self, completion.admitted_message.as_deref(), &mut turn, &compaction_gate, cli.output_format, local_estimate).await {
                        Ok(None) => {
                            recovery_requests.clear();
                            Err(error)
                        }
                        Err(recovery_error) => {
                            completion.failure = Some(json!({"stage":"compaction", "cause":format!("{recovery_error:#}")}));
                            if let Some(payload) = completion.sdk_result.as_mut() {
                                payload["stop_reason"] = if is_turn_cancel_error(&recovery_error) { json!("cancelled") } else { Value::Null };
                                payload["structured_output"] = Value::Null;
                            }
                            Err(recovery_error)
                        }
                        Ok(Some(admitted)) => {
                            let previous = completion.sdk_result.take();
                            *completion = TurnCompletion { admitted_message: Some(admitted), queued: completion.queued.take(), ..Default::default() };
                            // Retrying after compaction stays inside this turn and
                            // keeps its ownership; a failure here would mean the
                            // lease was lost, so it must not be ignored.
                            let result = self.run_timed_turn(cli, prompt, input, origin, publish, &mut turn, completion, turn_lease.clone(), &compaction_gate).await;
                            completion.sdk_result = Some(merge_attempt_results(previous, completion.sdk_result.take()));
                            result
                        }
                    }
                }
                result => result,
            }
        }.await;
        if self.sdk_interrupted() {
            result = Err(anyhow::anyhow!("Interrupted by SDK host"));
        }
        let status = match &result {
            Err(error) if is_turn_cancel_error(error) => {
                deepseek_code_core::db::turn_repo::TurnStatus::Cancelled
            }
            Err(_) => deepseek_code_core::db::turn_repo::TurnStatus::Failed,
            Ok(_) => completion
                .status
                .unwrap_or(deepseek_code_core::db::turn_repo::TurnStatus::Failed),
        };
        if !recovery_requests.is_empty() {
            recovery_requests.extend(completion.requests.iter().cloned());
            let segment = turn.ensure_segment()?;
            turn.history().save_segment(&segment,SegmentUpdate {
                snapshots: Some(&json!(recovery_requests)), ..Default::default()
            })?;
        }
        let record = turn.finish(status)?;
        drop(turn_lease);
        let terminal_event = json!({"type":"request_turn_end", "turnId":record.turn_id,
            "outcome":status, "failure":completion.failure,
            "timestampMs":chrono::Utc::now().timestamp_millis()});
        if let Err(error) =
            crate::request_attempts::record(&self.paths.data_dir, &self.id, &terminal_event)
        {
            crate::compaction::notice(&format!("Could not save request outcome: {error}"));
        }
        if cli.output_format == OutputFormat::StreamJson {
            emit_json(
                &json!({"type":"turn_timing","turn":record,"assistant_id":turn.message_id()}),
            )?;
        }
        if cli.output_format != OutputFormat::Text && (publish || result.is_err()) {
            let error = result.as_ref().err().map(|error| format!("{error:#}"));
            let cost = deepseek_code_core::services::usage::session_cost(
                &self.store.db,
                &self.id,
                &self.paths.read_config()?,
            )
            .map(|cost| cost["known_subtotal_usd"].as_f64().unwrap_or(0.0))
            .unwrap_or(0.0);
            let mut payload = complete_sdk_result(completion.sdk_result.take(), cost);
            payload["usage"] = self
                .selected_session()?
                .repository()
                .turn_usage(&record.turn_id, sdk_usage_format)?;
            // Both counts cover the submitted prompt so far, so the last result
            // of a run that continued by itself has the totals.
            let requests = payload["num_requests"].as_u64().unwrap_or(0);
            let earlier = self
                .run_reported_requests
                .fetch_add(requests, std::sync::atomic::Ordering::Relaxed);
            payload["num_requests"] = json!(earlier + requests);
            payload["num_turns"] = json!(self.run_turns.load(std::sync::atomic::Ordering::Relaxed));
            payload["session_id"] = json!(self.id);
            payload["subtype"] = json!(crate::sdk_messages::result_subtype(error.as_deref()));
            payload["is_error"] = json!(result.is_err());
            payload["error"] = json!(error);
            payload["duration_ms"] = json!(record.elapsed_ms.unwrap_or(0));
            payload["duration_api_ms"] = json!(record.elapsed_ms.unwrap_or(0));
            payload["turn"] = json!(record);
            if cli.output_format == OutputFormat::Json
                && result.is_ok()
                && self.defers_json_result()
            {
                // A completion notification may still wake another turn, even
                // when the task finished before this turn did. The wait loop
                // flushes the last held document once the run is final.
                *self.pending_json_result.lock().unwrap() = Some(payload);
            } else {
                *self.pending_json_result.lock().unwrap() = None;
                emit_json(&payload)?;
            }
        }
        if status == deepseek_code_core::db::turn_repo::TurnStatus::Completed {
            if let Some(pending) = completion.suggestion.take().and_then(|(capture, origin)| {
                let guard = Arc::new(origin.complete(turn.message_id()?).ok()??);
                Some(crate::prompt_suggestion::Pending { capture, guard })
            }) {
                if self.sdk_permissions.is_some()
                    || (input.is_none()
                        && self.coordination_mode
                            != crate::local_coordination::RegistrationMode::HostOwned)
                {
                    // SDK input and the one-shot worker own their follow-up lifetime.
                    *self.pending_suggestion.lock().unwrap() = Some(pending);
                } else {
                    tokio::spawn(deepseek_code_core::foreground::inherit(pending.generate()));
                }
            }
        }
        if cli.output_format != OutputFormat::Text {
            result.map_err(|error| {
                if error
                    .downcast_ref::<crate::output::ReportedError>()
                    .is_some()
                {
                    error
                } else {
                    crate::output::ReportedError(format!("{error:#}")).into()
                }
            })
        } else {
            result
        }
    }
}
