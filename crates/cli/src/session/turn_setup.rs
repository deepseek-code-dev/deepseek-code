use super::*;

impl Session {
    pub(crate) fn waiting_for_continue(&self) -> bool {
        self.waiting_for_continue
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn configure_turn_host(&self, terminal_input: bool) -> Result<()> {
        let approval_available = terminal_input
            || (self.sdk_permissions.is_some() && !self.sdk_overrides.disable_tool_approval)
            || std::env::var_os(deepseek_code_core::services::background_sessions::CONTROL_ENV)
                .is_some();
        self.engine.set_auto_manual_interactive(approval_available);
        self.engine
            .set_permission_host_available(approval_available);
        self.engine.set_local_goal_frontend(
            deepseek_code_core::services::background_sessions::worker_directory(
                &self.paths.data_dir,
                &self.id,
            )?
            .is_some(),
        );
        self.permissions
            .set_session_rules(&self.id, crate::permission_commands::load(self)?);
        Ok(())
    }

    pub(crate) fn admitted_request_launch(&self) -> RequestLaunch {
        let mut launch = self
            .request_launch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !self.admits_launch_options() {
            launch.effort = None;
            launch.max_tokens = None;
        }
        launch
    }

    /// Build the request in the owning frontend. The caller supplies its rows.
    pub(crate) async fn request_template(&self, launch: RequestLaunch) -> Result<ChatRequest> {
        let mut system = match &self.sdk_overrides.system_prompt {
            Some(prompt) => prompt.clone(),
            None => launch.system,
        };
        let response_schema = match &self.sdk_overrides.response_schema {
            Some(schema) => Some(schema.clone()),
            None => launch.schema,
        };
        let hook_context = deepseek_code_core::services::session_hooks::context(
            &self.hook_service_context(),
            &self.id,
        )?;
        if !hook_context.is_empty() {
            system.push_str("\nSessionStart hook context:\n");
            system.push_str(&hook_context);
            system.push('\n');
        }
        system.push_str(&crate::display_commands::style_prompt(self)?);
        system.push_str(&crate::ide_commands::selection_prompt(self).await?);
        if let Some(extra) = self.session_system_prompt()? {
            system.push_str(&extra);
        }
        Ok(ChatRequest {
            conversation_id: self.id.clone(),
            context_boundary: None,
            assistant_message_id: None,
            messages: Vec::new(),
            model: self.binding_state().model.clone(),
            provider_id: if self.auto_route {
                None
            } else {
                Some(self.binding_state().provider_id.clone())
            },
            effort: crate::session_commands::effective_effort(self, launch.effort.as_deref())?,
            system_prompt: Some(system),
            standalone_frontend: true,
            max_tokens: launch.max_tokens,
            max_requests: None,
            response_schema,
            workspace_path: Some(self.workspace.to_string_lossy().into_owned()),
            temperature: None,
            top_p: None,
            reasoning_mode: None,
            session_origin: Some(deepseek_code_core::prompt::SessionOrigin {
                surface: "cli".to_string(),
                sender_id: std::env::var("USER")
                    .or_else(|_| std::env::var("USERNAME"))
                    .ok()
                    .filter(|s| !s.trim().is_empty()),
                ..Default::default()
            }),
        })
    }

    pub(crate) async fn prepare_request_host(&self, terminal_input: bool) -> Result<bool> {
        self.configure_turn_host(terminal_input)?;
        let local_terminal = self.local_terminal_owns_turn(terminal_input)?;
        let context_usage = if local_terminal {
            match (
                self.context_window().await.filter(|window| *window > 0),
                crate::session_commands::active_history(self),
            ) {
                (Some(window), Ok((_, used))) => Some((used as u64, window as u64)),
                _ => None,
            }
        } else {
            None
        };
        self.engine.set_context_usage(context_usage);
        Ok(local_terminal)
    }

    /// Whether a local terminal owns this turn: it either passed its input
    /// reader, or the turn runs in the session worker of a live terminal, whose
    /// control directory proves ownership. The worker case has no `input`.
    pub(super) fn local_terminal_owns_turn(&self, terminal_input: bool) -> Result<bool> {
        Ok(self.sdk_permissions.is_none()
            && (terminal_input
                || deepseek_code_core::services::background_sessions::worker_directory(
                    &self.paths.data_dir,
                    &self.id,
                )?
                .is_some()))
    }

    pub(crate) fn allow_automatic_wake(&self) {
        self.waiting_for_continue
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// A user-submitted prompt starts fresh `--max-turns` and `--max-requests`
    /// budgets. Notification wake-ups keep counting against the run that
    /// produced the managed work.
    pub(super) fn begin_run(&self) {
        self.run_model_requests
            .store(0, std::sync::atomic::Ordering::Relaxed);
        self.run_turns
            .store(0, std::sync::atomic::Ordering::Relaxed);
        self.run_reported_requests
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// The budget this run has used up, as the reason shown to the user.
    pub(crate) fn run_limit(&self, cli: &Cli) -> Option<&'static str> {
        let turns = self.run_turns.load(std::sync::atomic::Ordering::Relaxed);
        if cli.max_turns.is_some_and(|limit| turns >= u64::from(limit)) {
            Some(crate::background_commands::TURN_LIMIT)
        } else if cli
            .max_requests
            .is_some_and(|limit| self.run_requests() >= u64::from(limit))
        {
            Some(crate::background_commands::REQUEST_LIMIT)
        } else {
            None
        }
    }

    pub(crate) fn run_requests(&self) -> u64 {
        self.run_model_requests
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(super) fn record_run_requests(&self, requests: u64) {
        self.run_model_requests
            .fetch_add(requests, std::sync::atomic::Ordering::Relaxed);
    }

    /// One-shot JSON output: hold the turn's document while managed background
    /// work can still start another turn.
    pub(crate) fn defer_json_result(&self, defer: bool) {
        self.defer_json_result
            .store(defer, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn defers_json_result(&self) -> bool {
        self.defer_json_result
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Writes the single result a deferred one-shot JSON run kept back.
    pub(crate) fn flush_pending_json_result(&self) -> Result<()> {
        let pending = self.pending_json_result.lock().unwrap().take();
        if let Some(payload) = pending {
            emit_json(&payload)?;
        }
        Ok(())
    }

    /// Keeps idle notifications and remote prompts from starting a turn until
    /// the user submits explicit input. Used while another process owns the
    /// session, so observation never auto-submits queued work.
    pub(crate) fn hold_automatic_wake(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let last = self.store.db.last_inputs(&self.id).map_or(i64::MAX, |(last, _)| last);
        self.inputs_before_wait.store(last, Relaxed);
        self.waiting_for_continue.store(true, Relaxed);
    }

    /// Ends the wait of a restored session when the user has sent it a message
    /// since, for example with `dcl sessions send`. Returns whether it still waits.
    pub(crate) fn still_waiting(&self) -> Result<bool> {
        if !self.waiting_for_continue() {
            return Ok(false);
        }
        let (last, typed) = self.store.db.last_inputs(&self.id)?;
        let before = self.inputs_before_wait.load(std::sync::atomic::Ordering::Relaxed);
        if last <= before || crate::observe::execution_lease_active(self)? {
            return Ok(true);
        }
        if typed <= before {
            // Only a newly admitted, explicitly configured trigger can end this wait.
            // Do not promote scheduled input to typed user authority.
            let Some(item) = self.store.db.next_desktop_input(&self.id)? else { return Ok(true); };
            if item.id <= before || !item.request_id.starts_with("watch:")
                || !deepseek_code_core::services::watch::Watches::new(&self.paths)
                    .wakes_idle(self.selected_session()?.incarnation(), &item)? {
                return Ok(true);
            }
        }
        self.allow_automatic_wake();
        Ok(false)
    }
}
