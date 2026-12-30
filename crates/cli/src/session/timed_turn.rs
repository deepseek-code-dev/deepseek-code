use super::*;

impl Session {
    pub(super) async fn run_timed_turn(
        &self,
        cli: &Cli,
        prompt: &str,
        input: &mut Option<TerminalInput>,
        origin: TurnOrigin<'_>,
        publish: bool,
        turn: &mut deepseek_code_core::db::turn_repo::TurnTimer,
        completion: &mut TurnCompletion<'_>,
        execution_lease: Option<
            std::sync::Arc<deepseek_code_core::services::session_messages::ExecutionLease>,
        >,
        compaction_gate: &deepseek_code_core::services::compaction::AutoCompactionGate,
    ) -> Result<()> {
        let hook_wake = origin == TurnOrigin::HookWake;
        let retry = completion.admitted_message.is_some();
        let from_user = origin.permits_local_vault(self.local_vault_input, retry);
        let content = match origin {
            TurnOrigin::Queue(_, content) => Some(content),
            _ => self.sdk_content.as_ref(),
        };
        let transcript = turn.history();
        // Captures the signal count synchronously, before any await. A Ctrl-C
        // delivered while an event is being handled is therefore still seen by
        // the next wait, instead of becoming that wait's baseline.
        let mut interrupt = crate::signals::interrupt_scope();

        // Each later turn start re-observes the workspace even when the path
        // did not change, so a branch checkout made elsewhere becomes visible.
        if let Some(guard) = self.coordination.as_ref() {
            guard.request_workspace_refresh(self.workspace.clone());
        }
        let _coordination_activity = CoordinationActivity::new(self.coordination.as_ref());
        self.sdk_cancellable(
            deepseek_code_core::services::lifecycle_events::check_configuration(
                &self.hook_service_context(),
                &self.workspace,
                &self.id,
            ),
        )
        .await?;
        let turn_goal =
            deepseek_code_core::services::session_goals::active(&self.store.db, &self.id)?;
        if let Err(error) = crate::ide_commands::restore(self).await {
            crate::terminal::release_handoff();
            eprintln!("IDE connection unavailable: {error:#}");
            self.ide.disconnect().await;
        }
        {
            use deepseek_code_core::mcp::extension_watch::ExtensionWatch;
            let mut guard = self.extension_watch.lock().await;
            if guard.as_ref().is_some_and(|w| w.workspace != self.workspace) {
                *guard = None;
            }
            let watch = guard.get_or_insert_with(|| ExtensionWatch::new(&self.paths.data_dir, &self.workspace));
            if watch.settle().await {
                crate::compaction::notice("Skills reloaded");
            }
        }
        self.sdk_cancellable(self.reload_plugins()).await?;
        if cli.output_format == OutputFormat::StreamJson {
            let init = self.sdk_init_message().await?;
            crate::sdk_messages::emit_init_once(|| init)?;
        }
        *self.request_launch.lock().unwrap_or_else(|e| e.into_inner()) =
            RequestLaunch::try_from(cli)?;
        self.configure_turn_host(input.is_some())?;
        let context_window = self.context_window().await;
        // Do not spend a summary request on old history when the new plain
        // prompt alone already exceeds the transport's UTF-8 estimate.
        if content.is_none() && completion.admitted_message.is_none() && !hook_wake {
            if let Some(window) = context_window.filter(|&n| n > 0) {
                let estimated = prompt.len().div_ceil(3);
                anyhow::ensure!(
                    estimated <= window as usize,
                    "Current input cannot fit: estimated {estimated} + reserve 0 > window {window}; send large text as an attachment or choose a larger window"
                );
            }
        }
        let compaction_failed = if completion.admitted_message.is_none() {
            crate::session_commands::prepare_turn(
                self,
                context_window,
                execution_lease.clone(),
                compaction_gate,
                cli.output_format,
            )
            .await?
        } else {
            false
        };
        // Read the history and its compaction boundary in one store view, so the
        // request reports the context it actually sends.
        let (mut history, context_boundary) = self.store.model_history_with_boundary(
            &self.id,
            &self.selected_provider().await?.provider.api_format,
        )?;
        // Keep normal turns prefix-stable for Prompt Cache: only replay an
        // already-persisted microcompact cursor here; advancing microcompact is
        // reserved as a fallback when full/summary compaction fails.
        if compaction_failed {
            if deepseek_code_core::services::compaction::microcompact(
                &self.selected_session()?,
                context_boundary.as_deref(),
                &mut history,
                self.context_window().await,
            )? {
                crate::compaction::notice(
                    "Auto-compact failed; cleared older tool results as fallback to save context.",
                );
            }
        } else {
            deepseek_code_core::services::compaction::replay_saved_microcompact(
                &self.selected_session()?,
                context_boundary.as_deref(),
                &mut history,
            )?;
        }
        let mut chat_request = self.request_template(self.admitted_request_launch()).await?;
        let structured_output = chat_request.response_schema.is_some();
        let cwd = &self.workspace;
        let mut checkpoint = if hook_wake || completion.queued.is_some() {
            None
        } else {
            let user_message_id = match &completion.admitted_message {
                Some(id) => id,
                None => {
                    let id = origin
                        .admit(&self.selected_session()?, prompt, content)
                        .context("Persisting CLI user message")?;
                    history.push(json!({"role":"user","origin":origin.tag(),"id":id,"content":content.cloned().unwrap_or(json!(prompt))}));
                    completion.admitted_message.insert(id)
                }
            };
            match deepseek_code_core::services::checkpoints::capture(
                &self.paths.data_dir,
                &self.id,
                user_message_id,
                cwd,
            ) {
                Ok(capture) => Some(capture),
                Err(error) => {
                    // Outside Git there are no checkpoints by design; say nothing.
                    let not_git = format!("{error:#}").contains("requires a Git worktree");
                    if input.is_some() && !not_git {
                        crate::terminal::release_handoff();
                        eprintln!("Code checkpoint unavailable: {error:#}");
                    }
                    None
                }
            }
        };
        let mut assistant_id = turn.ensure_segment()?;
        if cli.output_format == OutputFormat::StreamJson {
            let mut timing = json!({"type":"turn_timing","turn":turn.record(),"assistant_id":assistant_id});
            if cli.replay_user_messages {
                timing["user_message_id"] = json!(completion.admitted_message);
            }
            emit_json(&timing)?;
        }
        let interactive_display = input.is_some()
            && cli.output_format == OutputFormat::Text
            && !cli.print
            && !cli.print_short
            && !crate::display_commands::load(self)?.focus;
        let local_terminal = self.prepare_request_host(input.is_some()).await?;
        let vault = input.as_ref().is_some_and(|reader| !reader.is_fixture())
            && self.sdk_permissions.is_none()
            && self.remote_relay().is_none()
            && Self::local_vault(&self.paths);
        self.engine.set_vault_frontend(vault && from_user);
        self.engine.set_vault_waits_for_user(vault && !from_user);
        let hint = if from_user && !vault && self.remote_relay().is_none() {
            crate::vault_panel::hint(&self.paths)
        } else if origin.permits_local_vault(true, retry) {
            self.worker_vault_hint
        } else {
            None
        };
        self.engine.set_vault_hint(hint);
        chat_request.context_boundary = context_boundary;
        chat_request.assistant_message_id = Some(assistant_id.clone());
        chat_request.messages = history;
        chat_request.max_requests = cli.max_requests.map(|limit| {
            let spent = turn_goal.as_ref().map_or_else(
                || self.run_requests(),
                |g| g.model_requests.saturating_sub(g.run_start_requests),
            );
            limit
                .saturating_sub(spent.min(u64::from(u32::MAX)) as u32)
                .max(1)
        });
        if !hook_wake
            && (self.sdk_overrides.prompt_suggestions
                || input.is_some()
                || local_terminal && crate::prompt_suggestion::foreground_worker(self))
            && crate::prompt_suggestion::enabled(&self.paths.data_dir)
        {
            completion.suggestion =
                deepseek_code_core::session_files::suggestion::SuggestionTurn::begin(
                    self.store.db.clone(),
                    &self.id,
                    &turn.record().turn_id,
                    &self.binding_state().model,
                    &self.binding_state().provider_id,
                )
                .ok()
                .flatten()
                .map(|origin| (Default::default(), origin));
        }
        let suggestion_capture = completion
            .suggestion
            .as_ref()
            .map(|(capture, _)| capture.clone());
        let initial_status_bar = if interactive_display {
            Some(crate::session_commands::status_bar(self).await)
        } else {
            None
        };
        let initial_model_label = initial_status_bar
            .as_ref()
            .map(|bar| bar.render_single_line(self.permission_mode()));
        let pinned_prompt = (!crate::background_commands::is_notification(prompt))
            .then(|| prompt.to_owned());
        let mut progress = crate::terminal::live::TurnDisplay::new_with_status_bar(
            interactive_display,
            self.permission_mode(),
            &self.paths.layout().config_file("keybindings.json"),
            crate::repl::recalled_lines(self)?,
            Some(&self.paths.data_dir),
            initial_model_label,
            initial_status_bar,
            pinned_prompt,
            None,
        )?
        .with_workspace(&self.workspace);
        progress.restore_numbers(self)?;
        progress.set_session_context(self, self.selected_session()?);
        if progress.is_live() {
            progress.set_transcript(crate::repl::transcript(self).unwrap_or_default());
            progress.set_todos(crate::background_commands::todo_items(
                &self.paths,
                &self.id,
            ));
        }
        let mut hook_progress = deepseek_code_core::services::hook_progress::subscribe(&self.id);
        progress.hook_snapshot(hook_progress.snapshot());
        let mut side_request: Option<
            std::pin::Pin<Box<dyn std::future::Future<Output = Result<String>> + Send + '_>>,
        > = None;
        let mut mcp_task: Option<
            std::pin::Pin<
                Box<dyn std::future::Future<Output = crate::mcp_menu::LiveMcpOutcome> + Send + '_>,
            >,
        > = None;
        let mut pending_mcp = std::collections::VecDeque::<crate::mcp_menu::LiveMcpAction>::new();
        // Messages typed during this turn that the model has not read yet.
        let mut pending_inputs = Vec::<String>::new();
        let mut refresh = tokio::time::interval(std::time::Duration::from_secs(1));
        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut remote_interrupts = self.remote_interrupts();
        let mut request = Box::pin(self.engine.send_cli_turn(
            chat_request,
            hook_wake,
            execution_lease,
            if hook_wake { None } else { suggestion_capture },
            compaction_gate.clone(),
        ));
        let worker_cancel =
            deepseek_code_core::services::background_sessions::wait_for_cancellation();
        tokio::pin!(worker_cancel);
        let finish_early =
            |progress: &mut crate::terminal::live::TurnDisplay,
             input: &mut Option<TerminalInput>,
             message: &str| {
                for action in progress.finish(Some(message)) {
                    match action {
                        crate::terminal::live::Action::Draft(draft) => {
                            if let Some(reader) = input.as_ref() {
                                reader.restore_draft(draft);
                            }
                        }
                        crate::terminal::live::Action::Submit(queued)
                        | crate::terminal::live::Action::Queue(queued) => {
                            if let Some(reader) = input.as_mut() {
                                reader.queue_prompt(queued);
                            }
                        }
                        _ => {}
                    }
                }
            };
        let mut events = loop {
            tokio::select! {
                biased;
                _ = self.sdk_cancelled() => {
                    self.engine.cancel_turn(&self.id).await;
                    finish_early(&mut progress, input, "Interrupted by SDK host");
                    bail!("Interrupted by SDK host");
                },
                _ = &mut worker_cancel => {
                    finish_early(&mut progress, input, "Background task cancelled before model request");
                    bail!("Background task cancelled before model request");
                },
                _ = remote_interrupts.next() => {
                    self.engine.cancel_turn(&self.id).await;
                    finish_early(&mut progress, input, "Interrupted by Remote Control");
                    bail!("Interrupted by Remote Control");
                },
                _ = interrupt.interrupted() => {
                    // The engine may have spawned its executor before the request
                    // future completed; cancel it so the turn and its owned tools
                    // are cleaned up instead of left running.
                    self.engine.cancel_turn(&self.id).await;
                    finish_early(&mut progress, input, "Interrupted before model request");
                    bail!("Interrupted before model request");
                },
                hooks = hook_progress.changed() => {
                    progress.hook_snapshot(hooks);
                },
                result = &mut request => match result {
                    Ok(events) => break events,
                    Err(error) => {
                        let message = format!("{error:#}");
                        finish_early(&mut progress, input, &message);
                        return Err(error);
                    }
                },
                _ = refresh.tick() => {
                    progress.tick();
                },
                action = progress.action() => {
                    if action.is_none() && crate::signals::terminating() {
                        self.engine.cancel_turn(&self.id).await;
                        finish_early(&mut progress, input, "Interrupted before model request");
                        bail!("Interrupted before model request");
                    }
                    match action.context("Live terminal input closed")? {
                        crate::terminal::live::Action::CyclePermission => {
                            match self.cycle_permission_mode().await {
                                Ok(mode) => progress.set_permission_mode(mode),
                                Err(error) => progress.notice(&format!("Permission mode: {error:#}")),
                            }
                        },
                        crate::terminal::live::Action::Cancel => {
                            self.engine.cancel_turn(&self.id).await;
                            finish_early(&mut progress, input, "Interrupted before model request");
                            bail!("Interrupted before model request");
                        },
                        crate::terminal::live::Action::GoalDecision { .. } => {
                            progress.notice("Goal proposals require the attached session frontend.");
                        },
                        crate::terminal::live::Action::Resume(target) => {
                            if let Some(reader) = input.as_mut() { reader.queue_prompt(format!("/resume {target}")); }
                            progress.notice("The selected session will open after this turn.");
                        },
                        crate::terminal::live::Action::Detach => {
                            progress.notice("This turn is not owned by a background worker.");
                        },
                        crate::terminal::live::Action::Queue(prompt) => {
                            pending_inputs.push(prompt.clone());
                            if let Some(reader) = input.as_mut() { reader.queue_prompt(prompt); }
                        },
                        crate::terminal::live::Action::Submit(prompt) => {
                            if crate::mcp_menu::is_live_mcp_command(&prompt) {
                                let action = crate::mcp_menu::LiveMcpAction::Command(prompt);
                                if mcp_task.is_none() {
                                    mcp_task = Some(Box::pin(crate::mcp_menu::run_live_mcp(self, action)));
                                } else {
                                    pending_mcp.push_back(action);
                                }
                            } else if let Some(message) = crate::session_commands::live_goal_command(self, &prompt)? {
                                progress.notice(&message);
                                progress.set_status_bar(crate::session_commands::status_bar(self).await);
                            } else if let Some(message) = crate::session_commands::live_inspection(self, &prompt).await {
                                if !matches!(prompt.trim(), "/effort +" | "/effort -") || !message.starts_with("Reasoning effort:") {
                                    progress.inspection(&prompt, &message);
                                }
                                progress.set_status_bar(crate::session_commands::status_bar(self).await);
                            } else if queues_mid_turn(&prompt) {
                                crate::images::share(&self.id, &prompt);
                                self.selected_session()?.enqueue_cli_input(deepseek_code_core::services::input_queue::QueueOrigin::User, &prompt)?;
                                pending_inputs.push(prompt);
                                progress.queued(pending_inputs.clone());
                            } else {
                                if let Some(notice) = crate::session_commands::queued_notice(&prompt) {
                                    progress.notice(&notice);
                                }
                                if let Some(reader) = input.as_mut() { reader.queue_prompt(prompt); }
                            }
                        },
                        crate::terminal::live::Action::BackgroundShell(id) => {
                            deepseek_code_core::tools::background_shell::request_background_call(&self.paths.data_dir, &self.id, &id)?;
                        },
                        crate::terminal::live::Action::SendNow => {
                            deepseek_code_core::tools::background_shell::request_background(&self.paths.data_dir, &self.id)?;
                        },
                        crate::terminal::live::Action::EditQueued => {
                            let taken = recall_queued(self, input, &pending_inputs)?;
                            pending_inputs.clear();
                            progress.queued(Vec::new());
                            if !taken.is_empty() { progress.set_draft(&taken.join("\n")); }
                        },
                        crate::terminal::live::Action::Draft(draft) => {
                            if let Some(reader) = input.as_ref() { reader.restore_draft(draft); }
                        },
                        crate::terminal::live::Action::SideQuestion(question) => {
                            if side_request.is_some() {
                                progress.notice("A side question is already running; wait for its answer before sending another.");
                            } else {
                                side_request = Some(Box::pin(async move {
                                    crate::background_commands::side_question(self, &question).await
                                }));
                            }
                        },
                        crate::terminal::live::Action::McpMenu(req) => {
                            let action = crate::mcp_menu::LiveMcpAction::Menu(req);
                            if mcp_task.is_none() {
                                mcp_task = Some(Box::pin(crate::mcp_menu::run_live_mcp(self, action)));
                            } else {
                                pending_mcp.push_back(action);
                            }
                        },
                    }
                },
                answer = async {
                    match side_request.as_mut() {
                        Some(request) => request.await,
                        None => std::future::pending().await,
                    }
                } => {
                    side_request = None;
                    match answer {
                        Ok(answer) => progress.notice(&format!("Side answer:\n{answer}")),
                        Err(error) => progress.notice(&format!("Side question failed: {error:#}")),
                    }
                },
                outcome = async {
                    match mcp_task.as_mut() {
                        Some(task) => task.await,
                        None => std::future::pending().await,
                    }
                } => {
                    mcp_task = None;
                    crate::mcp_menu::apply_live_outcome(&mut progress, outcome);
                    if let Some(next) = pending_mcp.pop_front() {
                        mcp_task = Some(Box::pin(crate::mcp_menu::run_live_mcp(self, next)));
                    }
                },
            }
        };
        let mut text = String::new();
        // Set when a tool runs, so text from the next model round starts on its own paragraph.
        let mut separate_text = false;
        // Where the text after the latest tool call begins. The result
        // reports that final reply, not the narration before earlier tools.
        let mut reply_start = 0;
        let mut separate_thinking = false;
        let mut thinking_text = String::new();
        let mut error = None;
        let mut completed = false;
        let mut stop = None::<String>;
        let mut snapshots = message_repo::PendingSnapshots::default();
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        let mut request_count = 0usize;
        best_effort_live_write(
            "request",
            crate::session_commands::save_live_requests(self, &[]),
        );
        let mut goal_requests = crate::session_commands::GoalRequests::default();
        let mut observed_plan_boundary =
            deepseek_code_core::services::plan_approval::latest_boundary(&self.store.db, &self.id)?;
        let mut tool_started = std::collections::HashMap::<String, std::time::Instant>::new();
        let mut tools = Vec::<message_repo::ToolCallRow>::new();
        // Notes added to approvals reach the model after the result and are
        // saved apart from it, as the user's words.
        let mut approval_notes = std::collections::HashMap::<String, Vec<String>>::new();
        let mut queued_inputs_by_tool = std::collections::HashMap::<
            String,
            Vec<deepseek_code_core::services::input_queue::DeliveredInput>,
        >::new();
        // The mode chosen with a plan, applied once the engine has approved it.
        let mut plan_mode_after: Option<(String, &'static str)> = None;
        let mut sdk_messages = if cli.output_format == OutputFormat::StreamJson {
            Some(
            crate::sdk_messages::Translator::new(&self.id, cli.include_partial_messages)
                .with_database(self.selected_session()?))
        } else { None };
        // num_requests and permission_denials for the json result, as stream-json reports them.
        let (mut model_rounds, mut round_open, mut denials) = (0u32, false, Vec::<Value>::new());
        // A worker publishes progress for its frontend. A direct print/json owner
        // does too, so a resumed terminal can observe the turn while it runs;
        // only an interactive terminal turn has its own live display.
        let background_transcript =
            std::env::var_os(deepseek_code_core::services::background_sessions::CONTROL_ENV)
                .is_some()
                || input.is_none()
                || cli.output_format != OutputFormat::Text;
        let mut live_transcript = BackgroundTranscript::default();
        let turn_result: Result<()> = async {
            loop {
                let event = tokio::select! {
                    _ = self.sdk_cancelled() => bail!("Interrupted by SDK host"),
                    hooks = hook_progress.changed() => { progress.hook_snapshot(hooks); continue; },
                    event = events.recv() => event.context("Engine stream closed before completion")?,
                    _ = &mut worker_cancel => bail!("Background task cancelled"),
                    _ = remote_interrupts.next() => bail!("Interrupted by Remote Control"),
                    _ = interrupt.interrupted() => bail!("Interrupted"),
                    _ = refresh.tick() => {
                        progress.tick();
                        if background_transcript {
                            best_effort_live_write("transcript", live_transcript.flush(&transcript, &assistant_id, &text, &thinking_text, &tools));
                        }
                        if interactive_display {
                            for notice in crate::background_commands::collect_completed(self)? { progress.background_notice(notice); }
                        }
                        continue;
                    },
                    action = progress.action() => {
                        if action.is_none() && crate::signals::terminating() {
                            bail!("Interrupted");
                        }
                        match action.context("Live terminal input closed")? {
                            crate::terminal::live::Action::CyclePermission => {
                                match self.cycle_permission_mode().await {
                                    Ok(mode) => progress.set_permission_mode(mode),
                                    Err(error) => progress.notice(&format!("Permission mode: {error:#}")),
                                }
                            },
                            crate::terminal::live::Action::Cancel => bail!("Interrupted"),
                            crate::terminal::live::Action::GoalDecision { .. } => progress.notice("Goal proposals require the attached session frontend."),
                            crate::terminal::live::Action::Resume(target) => {
                                if let Some(reader) = input.as_mut() { reader.queue_prompt(format!("/resume {target}")); }
                                progress.notice("The selected session will open after this turn.");
                            },
                            crate::terminal::live::Action::Detach => progress.notice("This turn is not owned by a background worker."),
                            crate::terminal::live::Action::Queue(prompt) => {
                                // Tracked with steered input so a later update keeps it on screen.
                                pending_inputs.push(prompt.clone());
                                if let Some(reader) = input.as_mut() { reader.queue_prompt(prompt); }
                            },
                            crate::terminal::live::Action::Submit(prompt) => {
                                if crate::mcp_menu::is_live_mcp_command(&prompt) {
                                    let action = crate::mcp_menu::LiveMcpAction::Command(prompt);
                                    if mcp_task.is_none() {
                                        mcp_task = Some(Box::pin(crate::mcp_menu::run_live_mcp(self, action)));
                                    } else {
                                        pending_mcp.push_back(action);
                                    }
                                } else if let Some(message) = crate::session_commands::live_goal_command(self, &prompt)? { progress.notice(&message); progress.set_status_bar(crate::session_commands::status_bar(self).await); }
                                // Answered here so status never waits for a long tool call.
                                else if let Some(message) = crate::session_commands::live_inspection(self, &prompt).await { if !matches!(prompt.trim(), "/effort +" | "/effort -") || !message.starts_with("Reasoning effort:") { progress.inspection(&prompt, &message); } progress.set_status_bar(crate::session_commands::status_bar(self).await); }
                                else if queues_mid_turn(&prompt) {
                                    // As in the reference CLI the model reads it after its next
                                    // tool results, or as the next prompt.
                                    crate::images::share(&self.id, &prompt);
                                    self.selected_session()?.enqueue_cli_input(deepseek_code_core::services::input_queue::QueueOrigin::User, &prompt)?;
                                    pending_inputs.push(prompt);
                                    progress.queued(pending_inputs.clone());
                                }
                                else {
                                    if let Some(notice) = crate::session_commands::queued_notice(&prompt) { progress.notice(&notice); }
                                    if let Some(reader)=input.as_mut() { reader.queue_prompt(prompt); }
                                }
                            },
                            crate::terminal::live::Action::BackgroundShell(id) => {
                                deepseek_code_core::tools::background_shell::request_background_call(&self.paths.data_dir, &self.id, &id)?;
                            },
                            crate::terminal::live::Action::SendNow => {
                                deepseek_code_core::tools::background_shell::request_background(&self.paths.data_dir, &self.id)?;
                            },
                            crate::terminal::live::Action::EditQueued => {
                                let taken = recall_queued(self, input, &pending_inputs)?;
                                pending_inputs.clear();
                                progress.queued(Vec::new());
                                if !taken.is_empty() { progress.set_draft(&taken.join("\n")); }
                            },
                            crate::terminal::live::Action::Draft(draft) => if let Some(reader)=input.as_ref() { reader.restore_draft(draft); },
                            crate::terminal::live::Action::SideQuestion(question) => {
                                if side_request.is_some() { progress.notice("A side question is already running; wait for its answer before sending another."); }
                                else { side_request=Some(Box::pin(async move { crate::background_commands::side_question(self,&question).await })); }
                            },
                            crate::terminal::live::Action::McpMenu(req) => {
                                let action = crate::mcp_menu::LiveMcpAction::Menu(req);
                                if mcp_task.is_none() {
                                    mcp_task = Some(Box::pin(crate::mcp_menu::run_live_mcp(self, action)));
                                } else {
                                    pending_mcp.push_back(action);
                                }
                            },
                        }
                        continue;
                    },
                    answer = async { match side_request.as_mut() {Some(request)=>request.await,None=>std::future::pending().await} } => {
                        side_request=None;
                        match answer { Ok(answer)=>progress.notice(&format!("Side answer:\n{answer}")),Err(error)=>progress.notice(&format!("Side question failed: {error:#}")) }
                        continue;
                    },
                    outcome = async { match mcp_task.as_mut() {Some(task)=>task.await,None=>std::future::pending().await} } => {
                        mcp_task=None;
                        crate::mcp_menu::apply_live_outcome(&mut progress, outcome);
                        if let Some(next) = pending_mcp.pop_front() {
                            mcp_task = Some(Box::pin(crate::mcp_menu::run_live_mcp(self, next)));
                        }
                        continue;
                    },
                };
                // Parallel execution reports both the ordinary completion and a
                // pipeline completion. Publish and retain each identical result once.
                if duplicate_tool_result(&event, &tools) {
                    continue;
                }
                if cli.output_format == OutputFormat::StreamJson {
                    if let EngineEvent::CompactionCompleted(report) = &event {
                        crate::compaction::emit_completion(cli.output_format, report)?;
                    } else if let Some(mut value) = event_json_with(&event, self.sdk_overrides.agent_progress_summaries) {
                        if let EngineEvent::ToolUseDone { tool_use_id, .. } = &event {
                            if let Some(timing) = live_transcript.durations.get(tool_use_id) { value["duration_ms"] = json!(timing.duration_ms); }
                        }
                        emit_json(&value)?;
                    }
                }
                if let Some(translator) = sdk_messages.as_mut() { translator.observe(&assistant_id, &event)?; }
                match &event {
                    // A provider may announce one round twice; count it once.
                    EngineEvent::MessageStart { .. } if !round_open => { model_rounds += 1; round_open = true; }
                    EngineEvent::MessageStart { .. } => {}
                    EngineEvent::ToolUseDone { tool_use_id, tool_name, tool_input, output, is_error: true } if crate::sdk_messages::is_permission_denial(output) => {
                        round_open = false;
                        denials.push(json!({"tool_name":tool_name,"tool_use_id":tool_use_id,"tool_input":tool_input}));
                    }
                    EngineEvent::Text(_) | EngineEvent::ToolUseStart { .. } | EngineEvent::ToolUseDone { .. } | EngineEvent::MessageStop { .. } => round_open = false,
                    _ => {}
                }
                // Track pending calls for every host so cancellation can settle
                // them; only background/JSON hosts publish intermediate rows.
                live_transcript.observe(&event, &mut tools);
                if background_transcript {
                    if matches!(&event, EngineEvent::ToolUseStart { .. } | EngineEvent::ToolUseDone { .. } | EngineEvent::PipelineToolResult { .. } | EngineEvent::ToolPermission { .. } | EngineEvent::AskUser { .. }) {
                        best_effort_live_write("transcript", live_transcript.flush(&transcript, &assistant_id, &text, &thinking_text, &tools));
                    }
                }
                match event {
                    EngineEvent::Text(delta) => {
                        let delta = if std::mem::take(&mut separate_text) && !text.is_empty() && !text.ends_with('\n') { format!("\n\n{delta}") } else { delta };
                        text.push_str(&delta);
                        if publish && cli.output_format == OutputFormat::Text {
                            progress.before_text(&delta);
                            if !progress.is_live() {
                                let mut out = crate::terminal_output::stdout_locked();
                                out.write_all(delta.as_bytes()).map_err(crate::terminal_output::stream_write_error)?;
                                out.flush()?;
                            }
                        }
                    },
                    EngineEvent::Thinking(delta) => {
                        if !delta.is_empty() {
                            if std::mem::take(&mut separate_thinking)
                                && !thinking_text.is_empty()
                                && !thinking_text.ends_with('\n')
                            {
                                thinking_text.push_str("\n\n");
                            }
                            thinking_text.push_str(&delta);
                        }
                        progress.record_thinking(&delta);
                        if cli.verbose { progress.before_text(&delta); if !progress.is_live() { eprint!("{delta}"); } }
                        else { progress.thinking(); }
                    },
                    EngineEvent::MessageStart { .. } => {
                        progress.flush_background_notices();
                        separate_thinking = true;
                        progress.response_started();
                    },
                    EngineEvent::MediaNotice(message) => {
                        if cli.output_format != OutputFormat::StreamJson { progress.notice(&message); }
                    },
                    EngineEvent::CompactionNotice(message) => {
                        if cli.output_format != OutputFormat::StreamJson { progress.compaction_notice(&message); }
                    },
                    EngineEvent::CompactionCompleted(report) => {
                        if cli.output_format != OutputFormat::StreamJson {
                            progress.notice(&crate::compaction::compact_output(&report, crate::compaction::terminal_width()));
                            progress.flush_background_notices();
                        }
                    },
                    EngineEvent::OcrProgress(ocr) => {
                        if ocr.done {
                            progress.set_activity("Working");
                        } else {
                            progress.set_activity(&crate::terminal::progress::running_activity(&ocr.message));
                        }
                    },
                    EngineEvent::ResourceAlert(alert) => {
                        progress.notice(&format!("● System resource warning: {}", alert.summary()));
                    },
                    EngineEvent::ContextReset { session_id, boundary_id, assistant_id: reserved, reason } if session_id == self.id => {
                        transcript.save_segment(&assistant_id, SegmentUpdate {
                            placement: SegmentPlacement::Before(&boundary_id), text: Some(&text), thinking: Some(&thinking_text),
                            tools: &tools, origins: Some(&live_transcript.origins), request_links: Some(&live_transcript.request_links),
                            durations: Some(&live_transcript.durations), inputs: Some(&queued_inputs_by_tool), notes: Some(&approval_notes),
                            snapshots: Some(&Value::Array(snapshots.for_storage())), ..Default::default()
                        })?;
                        assistant_id = turn.resume_reset_segment(reserved)?;
                        text.clear(); thinking_text.clear(); tools.clear(); snapshots.clear();
                        live_transcript.request_links.clear();
                        separate_thinking = false;
                        if background_transcript { live_transcript = BackgroundTranscript::default(); separate_text = false; }
                        match reason {
                            deepseek_code_core::native_engine::tool_loop::ContextResetReason::PlanApproval => {
                                observed_plan_boundary = Some(boundary_id);
                                progress.notice("Planning context cleared. The approved plan starts a fresh context in this session; prior messages remain archived.");
                            }
                            deepseek_code_core::native_engine::tool_loop::ContextResetReason::AutoCompact => {}
                        }
                        if progress.is_live() {
                            progress.set_status_bar(crate::session_commands::status_bar(self).await);
                        }
                    },
                    EngineEvent::SegmentRollover { session_id, assistant_id: reserved } if session_id == self.id => {
                        transcript.save_segment(&assistant_id, SegmentUpdate {
                            text: Some(&text),
                            thinking: (!thinking_text.is_empty()).then_some(thinking_text.as_str()),
                            tools: &tools,
                            origins: Some(&live_transcript.origins),
                            request_links: Some(&live_transcript.request_links),
                            durations: Some(&live_transcript.durations),
                            inputs: Some(&queued_inputs_by_tool),
                            notes: Some(&approval_notes),
                            snapshots: Some(&Value::Array(snapshots.for_storage())),
                            ..Default::default()
                        })?;
                        assistant_id = turn.resume_reset_segment(reserved)?;
                        text.clear();
                        reply_start = 0;
                        thinking_text.clear();
                        tools.clear();
                        snapshots.clear();
                        approval_notes.clear();
                        queued_inputs_by_tool.clear();
                        live_transcript = BackgroundTranscript::default();
                        separate_text = false;
                        separate_thinking = false;
                        best_effort_live_write(
                            "request",
                            crate::session_commands::save_live_requests(self, &[]),
                        );
                    },
                    EngineEvent::CheckpointRole { operator } => {
                        // The two roles' texts are separate replies.
                        separate_text = true;
                        separate_thinking = true;
                        reply_start = text.len();
                        progress.checkpoint_role(operator);
                    }
                    EngineEvent::AgentProgress { session_id, address, agent_type, status, tool_name } => progress.agent_progress(address, &session_id, &agent_type, &status, tool_name.as_deref()),
                    EngineEvent::Usage(value) => {
                        progress.reported_usage(&value);
                        if let Some(used) = value["input_including_cache"]
                            .as_u64()
                            .filter(|used| *used > 0)
                        {
                            progress.update_context_usage(used);
                        }
                    },
                    EngineEvent::Error(message) => { progress.clear(); error = Some(message); },
                    EngineEvent::MessageStop { full_text, stop_reason } => {
                        stop = stop_reason.clone();
                        if structured_output { text = full_text.clone(); reply_start = 0; }
                        if text.is_empty() && !full_text.is_empty() {
                            text = full_text;
                            reply_start = 0;
                            if publish && cli.output_format == OutputFormat::Text {
                                progress.before_text(&text);
                                if !progress.is_live() {
                                    crate::terminal_output::stdout_locked().write_all(text.as_bytes()).map_err(crate::terminal_output::stream_write_error)?;
                                }
                            }
                        }
                        if stop_reason.as_deref().is_some_and(|s| ["error", "panic", "stream_error", "interrupted", "failed", "cancelled", "max_iterations", "budget_warning", "max_tokens", "length", "incomplete"].contains(&s)) {
                            error.get_or_insert_with(|| format!("Turn stopped: {}", stop_reason.unwrap()));
                        }
                        completed = true; break;
                    },
                    EngineEvent::ToolPermission { request_id, tool_use_id, tool_name, input: tool_input } => {
                        progress.clear();
                        let auto = tool_name != "ExitPlanMode" && self.approval_auto_available().await;
                        let mut approval = (tool_name != "ExitPlanMode").then(|| crate::terminal::tool_view::approval(&tool_name, &tool_input, Some(&self.workspace), auto));
                        if let (Some(approval), Some(origin)) = (&mut approval, deepseek_code_core::native_engine::permission_response::toolscript_origin(&request_id)) {
                            approval.question = format!("From ToolScript (parent {})\n{}", origin.parent_tool_use_id, approval.question);
                        }
                        let question = match &approval {
                            Some(approval) => approval.text(),
                            None => format!("Review plan\n{}\n\n{}\n\nApprove this plan and leave plan mode? Implementation will use ask permissions. [y/N]",
                                tool_input["planFilePath"].as_str().unwrap_or(""), tool_input["plan"].as_str().unwrap_or("")),
                        };
                        let mut completion = self.engine.permission_completion(&request_id).await;
                        if *completion.borrow() { continue; }
                        if let Some(sdk) = &self.sdk_permissions {
                            let decision = tokio::select! {
                                biased;
                                _ = self.sdk_cancelled() => bail!("Interrupted by SDK host"),
                                _ = completion.changed() => None,
                                decision = sdk.ask(&request_id, &tool_use_id, &tool_name, &tool_input) => Some(decision?),
                            };
                            if let Some(decision) = decision {
                                let _ = self.engine.resume_with_permission(&request_id, decision).await;
                            } else { sdk.cancel_one(&request_id).await; }
                            progress.set_activity("Working");
                            continue;
                        }
                        // The remote client may answer first; a local answer cancels its prompt.
                        use crate::terminal::tool_view::http_approval;
                        // The remote relay only supports yes/no, not an explicit HTTP scope.
                        let mut remote = self.remote_relay().filter(|_| tool_name != http_approval::TOOL).map(|relay| relay.request_permission(&request_id, &tool_name, &tool_input, &tool_use_id, &question));
                        let (answer, remote_decided) = {
                            let tool = json!({"tool_name": tool_name, "input": tool_input, "tool_use_id": tool_use_id});
                            let answering = async {
                                if let Some(answer) = deepseek_code_core::services::background_sessions::worker_permission(&self.paths.data_dir, &self.id, &request_id, &question, tool).await? { Ok(answer) } else {
                                    if input.is_none() && tool_name == http_approval::TOOL {
                                        return Ok(String::new()); // No interactive scope selection.
                                    }
                                    anyhow::ensure!(input.is_some(), "Tool approval required in non-interactive mode; choose --permission-mode explicitly");
                                    match (&approval, progress.live.as_ref()) {
                                        (Some(approval), Some(live)) => {
                                            let reply = live.choice(approval.lines.clone(), approval.question.clone(), approval.options.clone());
                                            wait_answer(self, &mut progress, input, reply).await
                                        }
                                        _ => turn_answer(self, &mut progress, input, question).await,
                                    }
                                }
                            };
                            tokio::select! {
                                biased;
                                _ = completion.changed() => (None, false),
                                allowed = deepseek_code_core::services::remote_control::remote_decision(&mut remote) => (Some(if allowed { "y".to_owned() } else { "n".to_owned() }), true),
                                answer = answering => (Some(answer?), false),
                            }
                        };
                        if let Some(answer) = answer {
                            use deepseek_code_core::native_engine::permission_response::PermissionResponse;
                            use crate::terminal::tool_view::{Decision, Remember};
                            if tool_name == http_approval::TOOL {
                                let _ = self.engine.resume_with_answer(&request_id, http_approval::answer(&answer).into()).await;
                                progress.set_activity("Working");
                                continue;
                            }
                            let decision = match &approval {
                                Some(approval) => approval.decide(&answer),
                                None => Decision { allowed: ["y", "yes", "1", "\u{662f}", "\u{5141}\u{8bb8}"].contains(&answer.trim().to_lowercase().as_str()), grant: None, note: None },
                            };
                            if matches!(decision.grant, Some(Remember::BashSession | Remember::EditsSession)) {
                                let response = if decision.grant == Some(Remember::EditsSession) {
                                    PermissionResponse::AllowEditsForSession { updated_input: None, note: decision.note.clone() }
                                } else {
                                    PermissionResponse::AllowBashForSession { updated_input: None, note: decision.note.clone() }
                                };
                                let _ = self.engine.resume_with_permission(&request_id, response).await;
                                progress.set_activity("Working");
                                continue;
                            }
                            let commit = match decision.grant.as_ref() {
                                Some(grant) => match crate::permission_commands::remember_commit(self, grant).await {
                                    Ok(commit) => Some((commit, grant.clone())),
                                    Err(error) => { progress.notice(&format!("Approved once; the session grant was not saved: {error:#}")); None },
                                },
                                None => None,
                            };
                            let answer = if decision.allowed { "yes" } else { "no" };
                            if decision.allowed && (commit.is_some() || decision.note.is_some()) {
                                let grant = commit.as_ref().map(|(_, grant)| grant.clone());
                                if let Some(note) = &decision.note {
                                    approval_notes.entry(tool_use_id.clone()).or_default().push(note.clone());
                                }
                                let response = PermissionResponse::Allow { updated_input: None, commit: commit.map(|(commit, _)| commit), note: decision.note.clone() };
                                let _ = self.engine.resume_with_permission(&request_id, response).await;
                                match grant {
                                    Some(Remember::AcceptEdits) => progress.set_permission_mode("accept-edits"),
                                    Some(Remember::Auto) => progress.set_permission_mode("auto"),
                                    None | Some(Remember::Rule(_) | Remember::BashSession | Remember::EditsSession) => {}
                                }
                            } else if !decision.allowed && !remote_decided && approval.is_some() {
                                // As in the reference CLI: a bare No stops the turn; No with
                                // a note tells the model how to proceed instead.
                                let (message, interrupt) = decision.rejection();
                                let _ = self.engine.resume_with_permission(&request_id, PermissionResponse::Deny { message, interrupt }).await;
                            } else {
                                let _ = self.engine.resume_with_answer(&request_id, answer.into()).await;
                            }
                            if remote_decided {
                                if let Some(reader) = input.as_mut() { reader.dismiss_answer().await?; }
                                progress.notice(&format!("Remote Control {} {tool_name}.", if answer == "yes" { "allowed" } else { "denied" }));
                            }
                        } else if let Some(reader) = input.as_mut() {
                            reader.dismiss_answer().await?;
                        }
                        progress.set_activity("Working");
                    },
                    EngineEvent::AskUser { request_id, tool_use_id, tool_input, question, options } => {
                        progress.clear();
                        if tool_input["subtype"] == "elicitation" {
                            let answer = if let Some(runtime) = &self.sdk_hooks {
                                tokio::select! {
                                    _ = tokio::time::sleep(std::time::Duration::from_secs(295)) => json!({"action":"cancel"}),
                                    result = runtime.broker.request(tool_input.clone()) => result.unwrap_or_else(|_| json!({"action":"cancel"})),
                                }
                            } else {
                                let answer = if let Some(answer) = deepseek_code_core::services::background_sessions::worker_answer(&self.paths.data_dir, &self.id, &request_id, "question", &question).await? {
                                    answer
                                } else if input.is_some() {
                                    tokio::select! {
                                        _ = tokio::time::sleep(std::time::Duration::from_secs(295)) => "cancel".to_owned(),
                                        answer = turn_answer(self, &mut progress, input, question) => answer.unwrap_or_else(|_| "cancel".into()),
                                    }
                                } else { "cancel".into() };
                                deepseek_code_core::mcp::elicitation::user_response(&answer).unwrap_or_else(|error| {
                                    progress.notice(&format!("Invalid elicitation response; cancelled: {error}"));
                                    json!({"action":"cancel"})
                                })
                            };
                            self.engine.resume_with_answer(&request_id, answer.to_string()).await?;
                            progress.set_activity("Composing");
                            continue;
                        }
                        if let Some(sdk) = &self.sdk_permissions {
                            let answer = self.sdk_cancellable(sdk.ask_question(&request_id, &tool_use_id, &question, &tool_input)).await?;
                            if answer.is_none() && tool_input["planApproval"] == true {
                                bail!("SDK host declined the plan review");
                            }
                            self.engine.resume_with_question_answer(&request_id, answer).await?;
                            progress.set_activity("Composing");
                            continue;
                        }
                        if tool_input["planApproval"] == true {
                            // As in the reference CLI: a review menu, from this terminal or
                            // an attached frontend; typed answers keep the 1–5 choices.
                            let plan = tool_input["plan"].as_str().unwrap_or_default().to_owned();
                            let path = tool_input["planFilePath"].as_str().unwrap_or_default().to_owned();
                            let auto = self.auto_mode_available().await;
                            let bypass = tool_input["returnToBypass"] == true;
                            let menu = match deepseek_code_core::services::background_sessions::worker_plan(&self.paths.data_dir, &self.id, &request_id, &question, tool_input.clone()).await? {
                                Some(answer) => answer.strip_prefix("plan:").map(str::to_owned).ok_or(answer),
                                None => match progress.live.as_ref() {
                                    Some(live) if input.is_some() => {
                                        let width = crate::terminal::size().0.saturating_sub(1) as usize;
                                        let view = crate::terminal::plan_view::review(&plan, &path, auto, bypass, width);
                                        let reply = live.plan_choice(view.lines, view.question, view.options, view.footer);
                                        let answer = wait_answer(self, &mut progress, input, reply).await?;
                                        if answer == "edit" {
                                            crate::display_commands::edit_file(std::path::Path::new(&path), "").await?;
                                        }
                                        Ok(answer)
                                    }
                                    _ => Err(String::new()),
                                },
                            };
                            match menu {
                                Ok(answer) => {
                                    let decision = crate::terminal::plan_view::decide(&answer, auto, bypass);
                                    if decision.rejected && progress.is_live() {
                                        let width = crate::terminal::size().0.saturating_sub(1) as usize;
                                        progress.styled_lines(crate::terminal::plan_view::rejected(&plan, width));
                                    }
                                    if let Some(note) = &decision.note {
                                        self.selected_session()?.enqueue_cli_input(deepseek_code_core::services::input_queue::QueueOrigin::User, note)?;
                                    }
                                    self.engine.resume_with_answer(&request_id, decision.engine).await?;
                                    plan_mode_after = decision.mode.map(|mode| (tool_use_id.clone(), mode));
                                    if decision.stop {
                                        bail!("Tool permission interrupted the turn: the user rejected the plan");
                                    }
                                    progress.set_activity("Working");
                                    continue;
                                }
                                // A frontend without the menu answered as text.
                                Err(answer) if !answer.is_empty() => {
                                    self.engine.resume_with_answer(&request_id, answer).await?;
                                    progress.set_activity("Composing");
                                    continue;
                                }
                                Err(_) => {}
                            }
                        }
                        let prompt = question_prompt(&question, &options, &tool_input);
                        // A worker's frontend gets the options too, to show the menu.
                        let answer = if let Some(answer) = deepseek_code_core::services::background_sessions::worker_question(&self.paths.data_dir, &self.id, &request_id, &prompt, tool_input.clone()).await? {
                            answer
                        } else if let (Some(menu), Some(live), true) = (crate::terminal::question_menu::menu(&question, &tool_input), progress.live.as_ref(), input.is_some()) {
                            let reply = live.question_choice(menu.question.clone(), menu.options.clone(), menu.previews.clone(), menu.multi);
                            menu.answer(&wait_answer(self, &mut progress, input, reply).await?)
                        } else {
                            turn_answer(self, &mut progress, input, prompt).await?
                        };
                        let answer = chosen_options(&answer, &options, tool_input["multiSelect"] == true);
                        self.engine.resume_with_answer(&request_id, answer).await?;
                        progress.set_activity("Composing");
                    },
                    EngineEvent::QueuedInput(delivered) => {
                        // A stream-json host frame steered into this turn is
                        // replayed with its UUID when the model receives it,
                        // rather than when the host sent it.
                        let replay = self
                            .sdk_steered_replays
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .remove(&delivered.origin);
                        if cli.replay_user_messages {
                            if let Some(mut envelope) = replay {
                                envelope["session_id"] = json!(self.id);
                                envelope["user_message_id"] = json!(delivered.message_id);
                                emit_json(&envelope)?;
                            }
                        }
                        // Kept separate from approval notes and their authorization semantics.
                        // A durable steer item already has its own transcript row,
                        // saved by the handoff, and the stream-json `queued_input`
                        // event reports its delivery; only input with no row of its
                        // own is attached to the preceding tool result.
                        if delivered.message_id.is_none() {
                            if let Some(tool) = tools.last() {
                                let inputs = queued_inputs_by_tool.entry(tool.id.clone()).or_default();
                                inputs.push(delivered.clone());
                                transcript.save_segment(&assistant_id, SegmentUpdate {
                                    text: Some(&text), tools: std::slice::from_ref(tool),
                                    inputs: Some(&queued_inputs_by_tool), ..Default::default()
                                })?;
                            }
                        }
                        let text = delivered.text;
                        if let Some(index) = pending_inputs.iter().position(|pending| *pending == text) { pending_inputs.remove(index); }
                        progress.queued_delivered(&text);
                    },
                    EngineEvent::ToolUseStart { tool_use_id, tool_name, tool_input, display_title, .. } => {
                        tool_started.entry(tool_use_id.clone()).or_insert_with(std::time::Instant::now);
                        separate_text = true;
                        reply_start = text.len();
                        separate_thinking = true;
                        progress.clear();
                        if cli.verbose && !progress.is_live() { eprintln!("\n[{tool_name}]"); }
                        if tool_name == "Bash" {
                            if let Some(notice) = tool_input["command"].as_str().and_then(deepseek_code_core::tools::destructive_file_notice) {
                                progress.notice(notice);
                            }
                        }
                        progress.tool_started_named(&tool_use_id, &tool_name, &tool_input, display_title.as_deref());
                    },
                    EngineEvent::BashExecution { tool_use_id, started_at_ms } => {
                        progress.bash_execution(&tool_use_id, started_at_ms);
                    },
                    EngineEvent::ToolUseDone { tool_use_id, tool_name, tool_input, output, is_error }
                    | EngineEvent::PipelineToolResult { tool_use_id, tool_name, tool_input, output, is_error, .. } => {
                        // Attribute writes by native receipts, never requested paths alone.
                        // Dedicated session plans are runtime data, outside code rewind.
                        let plan_document = deepseek_code_core::services::plans::is_document_tool(
                            &self.paths.data_dir, &self.id, &tool_name, &tool_input,
                        );
                        if let Some(capture) = checkpoint.as_mut().filter(|_| !plan_document) {
                            if let Err(error) = capture.record_result(&tool_name, &output, is_error) {
                                progress.notice(&format!("Cannot checkpoint this tool's file: {error:#}"));
                            }
                        }
                        if matches!(tool_name.as_str(), "EnterPlanMode" | "ExitPlanMode") {
                            progress.set_permission_mode(self.permission_mode());
                        }
                        let body_duration = live_transcript.durations.get(&tool_use_id).map(|timing| std::time::Duration::from_millis(timing.duration_ms));
                        if let Some(start) = tool_started.remove(&tool_use_id) { live_transcript.durations.entry(tool_use_id.clone()).or_insert_with(|| {
                            let elapsed = start.elapsed().as_millis() as u64;
                            deepseek_code_core::db::message_repo::ToolTiming { started_at_ms: Some(chrono::Utc::now().timestamp_millis() - elapsed as i64), duration_ms: elapsed }
                        }); }
                        progress.tool_finished_with_duration(&tool_use_id, &tool_name, &tool_input, &output, is_error, body_duration);
                        if let Some((plan_tool, mode)) = plan_mode_after.take() {
                            if plan_tool == tool_use_id && !is_error {
                                match self.set_permission_mode(mode).await {
                                    Ok(()) => progress.set_permission_mode(mode),
                                    Err(error) => progress.notice(&format!("Plan approved; {mode} mode unavailable: {error:#}")),
                                }
                            } else if plan_tool != tool_use_id {
                                plan_mode_after = Some((plan_tool, mode));
                            }
                        }
                        let position = tools.iter().position(|tool| tool.id == tool_use_id);
                        // A legacy/mirrored completion can omit the input. Keep
                        // the richer input already seen for this occurrence
                        // instead of erasing the command/path.
                        let incoming = tool_input.to_string();
                        let input = if tool_input.as_object().is_none_or(|fields| fields.is_empty()) {
                            position
                                .and_then(|position| tools[position].input.clone())
                                .filter(|input| input != "{}" && input != "null")
                                .unwrap_or(incoming)
                        } else {
                            incoming
                        };
                        let row = message_repo::ToolCallRow { id: tool_use_id, message_id: String::new(), name: tool_name, input: Some(input), output: Some(output), is_error, sort_order: position.unwrap_or(tools.len()) as i64 };
                        if let Some(position) = position { tools[position] = row; } else { tools.push(row); }
                    },
                    EngineEvent::RequestSnapshot(snapshot) => {
                        goal_requests.observe(&snapshot);
                        let is_main = snapshot["source"] == "native_engine"
                            || snapshot.get("source").is_none();
                        if is_main {
                            if snapshot["status"] == "running" {
                                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                                {
                                    request_count += 1;
                                    // Repeated compaction and serialization leave large free
                                    // ranges between live allocations. Reclaim them in batches.
                                    if request_count.is_multiple_of(8) {
                                        // SAFETY: thread-safe glibc call, no user pointers.
                                        unsafe { libc::malloc_trim(0) };
                                    }
                                }
                                progress.sending();
                                // The worker journal is replayed on attach. Publish only
                                // the boundary, never the request body or credentials.
                                deepseek_code_core::services::session_worker::emit_event(
                                    &json!({"type":"request_sending"}),
                                )?;
                            }
                            if let Some(used) =
                                deepseek_code_core::request_usage::RequestTokens::from_snapshot(
                                    &snapshot,
                                )
                                .input_including_cache()
                                .filter(|used| *used > 0)
                                .or_else(|| {
                                    snapshot["contextUsage"]["estimated_input_tokens"]
                                        .as_u64()
                                        .filter(|used| *used > 0)
                                })
                            {
                                progress.update_context_usage(used);
                            }
                        }
                        snapshots.observe(snapshot);
                        best_effort_live_write("request", crate::session_commands::save_live_requests(self, snapshots.rows()));
                    },
                    EngineEvent::RequestAttempt(event) => {
                        if let Err(error) = crate::request_attempts::record(&self.paths.data_dir, &self.id, &event) {
                            progress.notice(&format!("Could not save request attempt log: {error}"));
                        }
                        if cli.output_format == OutputFormat::StreamJson { emit_json(&event)?; }
                        progress.request_attempt(&event);
                    },
                    EngineEvent::BudgetWarning { message, .. } => { progress.notice(&message); },
                    _ => {},
                }
            }
            Ok(())
        }.await.inspect_err(|error| completion.remember_stdout_failure(error));
        progress.clear();
        if let Some(translator) = sdk_messages.as_mut() {
            translator.finish()?;
        }
        // Join before persisting; only interruption cancels background hooks.
        if completed && turn_result.is_ok() && error.is_none() {
            self.engine.finish_turn(&self.id).await;
        } else {
            self.engine.cancel_turn(&self.id).await;
        }
        // After joining, drain the last reported snapshots for every frontend.
        {
            while let Ok(event) = events.try_recv() {
                live_transcript.observe(&event, &mut tools);
                match event {
                    EngineEvent::Text(delta) => {
                        if std::mem::take(&mut separate_text)
                            && !text.is_empty()
                            && !text.ends_with('\n')
                        {
                            text.push_str("\n\n");
                        }
                        text.push_str(&delta);
                    }
                    EngineEvent::Thinking(delta) => {
                        if !delta.is_empty() {
                            if std::mem::take(&mut separate_thinking)
                                && !thinking_text.is_empty()
                                && !thinking_text.ends_with('\n')
                            {
                                thinking_text.push_str("\n\n");
                            }
                            thinking_text.push_str(&delta);
                        }
                    }
                    EngineEvent::MessageStart { .. } => separate_thinking = true,
                    EngineEvent::ToolUseStart { .. } | EngineEvent::CheckpointRole { .. } => {
                        separate_text = true;
                        separate_thinking = true;
                        reply_start = text.len();
                    }
                    EngineEvent::MessageStop { full_text, .. } => {
                        if structured_output || text.is_empty() {
                            text = full_text;
                            reply_start = 0;
                        }
                    }
                    EngineEvent::ContextReset {
                        session_id,
                        boundary_id,
                        assistant_id: reserved,
                        reason,
                    } if session_id == self.id => {
                        transcript.save_segment(&assistant_id, SegmentUpdate {
                            placement: SegmentPlacement::Before(&boundary_id), text: Some(&text), thinking: Some(&thinking_text),
                            tools: &tools, origins: Some(&live_transcript.origins), request_links: Some(&live_transcript.request_links),
                            durations: Some(&live_transcript.durations), inputs: Some(&queued_inputs_by_tool), notes: Some(&approval_notes),
                            snapshots: Some(&Value::Array(snapshots.for_storage())), ..Default::default()
                        })?;
                        assistant_id = turn.resume_reset_segment(reserved)?;
                        text.clear();
                        reply_start = 0;
                        thinking_text.clear();
                        tools.clear();
                        snapshots.clear();
                        live_transcript = BackgroundTranscript::default();
                        separate_text = false;
                        separate_thinking = false;
                        if matches!(
                            reason,
                            deepseek_code_core::native_engine::tool_loop::ContextResetReason::PlanApproval
                        ) {
                            observed_plan_boundary = Some(boundary_id);
                        }
                    }
                    EngineEvent::SegmentRollover {
                        session_id,
                        assistant_id: reserved,
                    } if session_id == self.id => {
                        transcript.save_segment(&assistant_id, SegmentUpdate {
                            text: Some(&text),
                            thinking: (!thinking_text.is_empty()).then_some(thinking_text.as_str()),
                            tools: &tools,
                            origins: Some(&live_transcript.origins),
                            request_links: Some(&live_transcript.request_links),
                            durations: Some(&live_transcript.durations),
                            inputs: Some(&queued_inputs_by_tool),
                            notes: Some(&approval_notes),
                            snapshots: Some(&Value::Array(snapshots.for_storage())),
                            ..Default::default()
                        })?;
                        assistant_id = turn.resume_reset_segment(reserved)?;
                        text.clear();
                        reply_start = 0;
                        thinking_text.clear();
                        tools.clear();
                        snapshots.clear();
                        approval_notes.clear();
                        queued_inputs_by_tool.clear();
                        live_transcript = BackgroundTranscript::default();
                        separate_text = false;
                        separate_thinking = false;
                    }
                    EngineEvent::RequestSnapshot(snapshot) => {
                        goal_requests.observe(&snapshot);
                        snapshots.observe(snapshot);
                    }
                    EngineEvent::QueuedInput(delivered) => {
                        // Durable deliveries already have their own transcript row.
                        if delivered.message_id.is_none() {
                            if let Some(tool) = tools.last() {
                                queued_inputs_by_tool
                                    .entry(tool.id.clone())
                                    .or_default()
                                    .push(delivered);
                            }
                        }
                    }
                    _ => {}
                }
            }
            // The executor has stopped and reported completions have been
            // drained. Only now may unreported calls receive an unknown-outcome
            // error; never overwrite a real result with cancellation bookkeeping.
            if !completed || turn_result.is_err() || error.is_some() {
                live_transcript.finish_interrupted(&mut tools);
            }
            if background_transcript {
                live_transcript.dirty = true;
                best_effort_live_write(
                    "transcript",
                    live_transcript.flush(&transcript,
                        &assistant_id,
                        &text,
                        &thinking_text,
                        &tools,
                    ),
                );
            }
        }
        // The SDK stops the executor before polling this turn again. A closed
        // event stream can win the select against the already-set interrupt.
        let transport_cancelled = self.sdk_interrupted()
            || turn_result.as_ref().err().is_some_and(is_turn_cancel_error);
        if let Err(failure) = &turn_result {
            // Finalization includes the diagnostic in the CLI/SDK result. Keep
            // terminal loss recognizable as a cancellation across that boundary.
            error = Some(
                if failure
                    .downcast_ref::<io::Error>()
                    .is_some_and(crate::terminal_output::is_disconnected)
                {
                    format!("Interrupted by terminal loss: {failure}")
                } else {
                    failure.to_string()
                },
            );
        }
        if !completed && error.is_none() {
            error = Some("Incomplete response".into());
        }
        let terminal_status =
            if transport_cancelled || error.as_deref().is_some_and(is_turn_cancellation) {
                deepseek_code_core::db::turn_repo::TurnStatus::Cancelled
            } else {
                deepseek_code_core::db::turn_repo::terminal_status(
                    stop.as_deref(),
                    error.is_some() || !completed,
                )
            };
        if terminal_status == deepseek_code_core::db::turn_repo::TurnStatus::Cancelled {
            snapshots.interrupt_running(chrono::Utc::now().timestamp_millis());
        }
        // Cancellation may happen after the atomic boundary commit but before its event.
        let latest_boundary =
            deepseek_code_core::services::plan_approval::latest_boundary(&self.store.db, &self.id)?;
        if latest_boundary != observed_plan_boundary {
            if let Some(boundary) = latest_boundary {
                transcript.save_segment(&assistant_id, SegmentUpdate {
                            placement: SegmentPlacement::Before(&boundary), text: Some(&text), thinking: Some(&thinking_text),
                            tools: &tools, origins: Some(&live_transcript.origins), request_links: Some(&live_transcript.request_links),
                            inputs: Some(&queued_inputs_by_tool),
                            snapshots: Some(&Value::Array(snapshots.for_storage())), ..Default::default()
                        })?;
                assistant_id = turn.new_segment()?;
                text.clear();
                reply_start = 0;
                thinking_text.clear();
                tools.clear();
                snapshots.clear();
            }
        }
        if deepseek_code_core::services::background_sessions::worker_directory(
            &self.paths.data_dir,
            &self.id,
        )?
        .is_none()
        {
            if let Err(error) = self.set_permission_mode(self.permission_mode()).await {
                progress.notice(&format!("Could not save permission mode: {error:#}"));
            }
        }
        if let Some(capture) = checkpoint {
            if let Err(error) = deepseek_code_core::services::checkpoints::finish(capture) {
                progress.notice(&format!("Could not save code checkpoint: {error:#}"));
            }
        }
        transcript.save_segment(&assistant_id, SegmentUpdate {
            text: Some(&text),
            thinking: (!thinking_text.is_empty()).then_some(thinking_text.as_str()),
            tools: &tools, origins: Some(&live_transcript.origins),
            request_links: Some(&live_transcript.request_links),
            durations: Some(&live_transcript.durations), inputs: Some(&queued_inputs_by_tool),
            notes: Some(&approval_notes), snapshots: Some(&Value::Array(snapshots.for_storage())),
            ..Default::default()
        })?;
        best_effort_live_write(
            "request",
            crate::session_commands::save_live_requests(self, &[]),
        );
        let (tokens, requests, unreported) = goal_requests.usage();
        self.record_run_requests(requests);
        if let Some(goal) = turn_goal {
            deepseek_code_core::services::session_goals::record_turn(
                &self.store.db,
                &self.id,
                &goal.id,
                tokens,
                requests,
                unreported,
            )?;
        }
        completion.requests = snapshots.for_storage();
        completion.status = Some(terminal_status);
        // An abandoned attempt is kept for diagnostics and usage, but the
        // replacement owns this step's outcome: only a non-abandoned failure
        // can describe how the turn ended.
        completion.failure = completion.requests
            .iter()
            .rev()
            .filter(|snapshot| snapshot["abandonedForRecovery"] != true)
            .find_map(|snapshot| {
                snapshot
                    .get("failure")
                    .filter(|failure| !failure.is_null())
                    .cloned()
            });
        // A failed print already ended display for this turn. Keep its original
        // error while the remaining finalizers and SessionEnd hook run.
        let fatal_write = completion.stdout_failure.is_some();
        if publish || error.is_some() {
            match cli.output_format {
                OutputFormat::Text => {
                    if !fatal_write && !progress.is_live() && (input.is_none() || !crate::signals::terminating()) {
                        crate::terminal_output::finish_stream_line()
                            .inspect_err(|error| completion.remember_stdout_failure(error))?;
                    }
                }
                _ => {
                    let cost = deepseek_code_core::services::usage::session_cost(
                        &self.store.db,
                        &self.id,
                        &self.paths.read_config()?,
                    )
                    .map(|cost| cost["known_subtotal_usd"].as_f64().unwrap_or(0.0))
                    .unwrap_or(0.0);
                    completion.sdk_result = Some(
                        json!({"type":"result","subtype":crate::sdk_messages::result_subtype(error.as_deref()),"session_id":self.id,"result":final_reply(&text, reply_start),"is_error":error.is_some(),"error":error,"usage":{},
                            "num_requests":sdk_messages.as_ref().map_or(model_rounds, |t| t.turns),"total_cost_usd":cost,
                            "stop_reason":stop,"permission_denials":sdk_messages.as_ref().map_or_else(|| denials.clone(), |t| t.denials.clone()),"uuid":uuid::Uuid::new_v4().to_string(),
                            "structured_output":if error.is_none() && structured_output {serde_json::from_str::<Value>(&text).ok()} else {None}}),
                    );
                }
            }
        }
        if let Some(request) = side_request.take() {
            if error.is_none() {
                progress.set_activity("Main task complete \u{b7} finishing side question");
                tokio::pin!(request);
                loop {
                    tokio::select! {
                        answer = &mut request => {
                            match answer { Ok(answer)=>progress.notice(&format!("Side answer:\n{answer}")),Err(error)=>progress.notice(&format!("Side question failed: {error:#}")) }
                            break;
                        },
                        action = progress.action() => match action {
                            Some(crate::terminal::live::Action::CyclePermission) => {
                                match self.cycle_permission_mode().await { Ok(mode)=>progress.set_permission_mode(mode),Err(error)=>progress.notice(&format!("Permission mode: {error:#}")) }
                            },
                            Some(crate::terminal::live::Action::Cancel)|None => { progress.notice("Side question cancelled."); break; },
                            Some(crate::terminal::live::Action::Submit(prompt) | crate::terminal::live::Action::Queue(prompt)) => if let Some(reader)=input.as_mut() { reader.queue_prompt(prompt); },
                            Some(_) => progress.notice("Finishing the current side question; another can be sent from the next prompt."),
                        },
                        // The turn scope was created before this loop, so a
                        // Ctrl-C handled while an event above was processed is
                        // still observed here.
                        _ = interrupt.interrupted() => break,
                    }
                }
            }
        }
        if progress.is_live() {
            progress.set_running_shells(self.closing_shell_count().await);
            progress.set_running_agents(
                crate::background_commands::running_agents(&self.paths, &self.store.db, &self.id)
                    .len(),
            );
        }
        if error.is_some() {
            progress.finish_interrupted_calls();
        }
        let save_completion = progress.is_live();
        for action in progress.finish(error.as_deref()) {
            if let Some(reader) = input.as_mut() {
                match action {
                    crate::terminal::live::Action::Submit(prompt)
                    | crate::terminal::live::Action::Queue(prompt) => reader.queue_prompt(prompt),
                    crate::terminal::live::Action::SideQuestion(question) => {
                        reader.queue_prompt(format!("/btw {question}"))
                    }
                    crate::terminal::live::Action::Draft(draft) => reader.restore_draft(draft),
                    crate::terminal::live::Action::Resume(target) => reader.queue_prompt(format!("/resume {target}")),
                    crate::terminal::live::Action::CyclePermission => {
                        self.cycle_permission_mode().await?;
                    }
                    // Unread messages were already queued as the next prompts.
                    crate::terminal::live::Action::Cancel
                    | crate::terminal::live::Action::Detach
                    | crate::terminal::live::Action::GoalDecision { .. }
                    | crate::terminal::live::Action::McpMenu(_)
                    | crate::terminal::live::Action::EditQueued
                    | crate::terminal::live::Action::BackgroundShell(_)
                    | crate::terminal::live::Action::SendNow => {}
                }
            }
        }
        if save_completion {
            if let Err(error) = crate::repl::save_completion(self) {
                eprintln!("Could not save turn completion status: {error}");
            }
        }
        // The engine emits its public completion from inside the executor task.
        // Wait for that task to stop before this turn releases the session, so
        // the next turn cannot race the tail of the previous one. A pending
        // result is not completion: the executor still owns the session and a
        // new attempt remains refused until it actually ends.
        match self
            .engine
            .wait_for_executor(&self.id, std::time::Duration::from_secs(30))
            .await
        {
            deepseek_code_core::native_engine::ExecutorWait::Completed => {}
            deepseek_code_core::native_engine::ExecutorWait::Pending => eprintln!(
                "Executor for session {} is still cleaning up; the session remains owned.",
                self.id
            ),
        }
        if fatal_write {
            return turn_result;
        }
        if let Some(error) = error {
            if cli.output_format != OutputFormat::Text {
                return Err(
                    crate::output::ReportedError(format!("{error} (session {})", self.id)).into(),
                );
            }
            bail!("{error} (session {})", self.id);
        }
        Ok(())
    }
}
