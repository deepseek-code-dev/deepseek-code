use super::*;

impl Session {
    pub async fn start_hooks(&mut self, source: &str) -> Result<()> {
        self.ensure_writable_workspace("SessionStart hooks")?;
        if self.lifecycle_owned {
            return Ok(());
        }
        if !self.prepare_start_hooks(&self.id, &self.workspace).await? {
            return Ok(());
        }
        self.start_prepared_hooks(source).await
    }

    /// Decide whether this host owns the lifecycle for `id`, and that the hook
    /// configuration for `workspace` can be read.
    ///
    /// A resume or clear runs this against the target before it commits, so a
    /// failure leaves the current conversation and its incarnation untouched.
    pub(super) async fn prepare_start_hooks(&self, id: &str, workspace: &std::path::Path) -> Result<bool> {
        use deepseek_code_core::services::session_hooks;
        let context = self.hook_service_context();
        if !session_hooks::owns_lifecycle(&context, id)? {
            return Ok(false);
        }
        deepseek_code_core::services::lifecycle_events::check_configuration(
            &context, workspace, id,
        )
        .await?;
        Ok(true)
    }

    /// Run SessionStart hooks for the committed conversation.
    ///
    /// Called only after the preflight succeeded, so a hook failure is a
    /// diagnostic rather than a session failure: the committed identity and its
    /// registry row stay valid. Initial startup keeps the returned cancellation
    /// so an interrupted first hook still fails the launch.
    pub(super) async fn start_prepared_hooks(&mut self, source: &str) -> Result<()> {
        use deepseek_code_core::services::session_hooks;
        self.lifecycle_owned = true;
        self.host_lifecycle_owned = true;
        let context = self.hook_service_context();
        let state = self.binding_state();
        let outcome = tokio::select! {
            result = crate::hook_progress::during(&self.id, true, session_hooks::start_with_output(&context, &self.workspace, &self.id, source, &state.model)) => result,
            _ = crate::signals::interrupted() => anyhow::bail!("SessionStart hooks interrupted"),
            _ = deepseek_code_core::services::background_sessions::wait_for_cancellation() => anyhow::bail!("SessionStart hooks cancelled"),
        };
        match outcome {
            Ok(outcome) => {
                self.initial_hook_message = outcome.initial_user_message;
                for warning in outcome.warnings {
                    eprintln!("Hook: {warning}");
                }
            }
            Err(error) => eprintln!("SessionStart hook: {error:#}"),
        }
        Ok(())
    }

    /// Run the already-preflighted hooks after a committed switch.
    ///
    /// The conversation and its registry incarnation are already committed, so a
    /// cancellation here is one bounded diagnostic: the caller still returns the
    /// successful switch instead of an error the switch could not undo.
    pub(super) async fn finish_committed_start_hooks(&mut self, source: &str) {
        if let Err(error) = self.start_prepared_hooks(source).await {
            eprintln!("SessionStart hook: {error:#}");
        }
    }

    pub async fn end_hooks(&mut self, reason: &str) {
        if !std::mem::take(&mut self.lifecycle_owned) {
            return;
        }
        self.binding.close_model_transport(&self.id);
        let context = self.hook_service_context();
        for warning in crate::hook_progress::during(
            &self.id,
            true,
            deepseek_code_core::services::session_hooks::end(
                &context,
                &self.workspace,
                &self.id,
                reason,
                deepseek_code_core::services::session_hooks::end_timeout(),
            ),
        )
        .await
        {
            eprintln!("Hook: {warning}");
        }
    }

    pub(crate) fn hook_service_context(&self) -> deepseek_code_core::services::ServiceContext {
        deepseek_code_core::services::ServiceContext {
            paths: self.paths.clone(),
            db: self.store.db.clone(),
            credentials: Arc::new(deepseek_code_core::services::EnvironmentCredentials),
        }
    }

    pub(crate) fn set_session_system_prompt(&mut self, prompt: String) -> Result<()> {
        self.selected_session()?
            .repository()
            .set_preference(
                deepseek_code_core::db::session_store::settings::EXTRA_SYSTEM_PROMPT,
                Some(&prompt),
            )
    }

    pub(crate) fn session_system_prompt(&self) -> Result<Option<String>> {
        self.selected_session()?.repository().preference(
            deepseek_code_core::db::session_store::settings::EXTRA_SYSTEM_PROMPT,
        )
    }

    pub(crate) fn set_pending_initial_prompt(&mut self, prompt: String) {
        self.pending_initial_prompt = Some((self.id.clone(), prompt));
    }

    pub(crate) fn take_pending_initial_prompt(&mut self) -> Option<String> {
        self.pending_initial_prompt
            .take()
            .filter(|(id, _)| id == &self.id)
            .map(|(_, prompt)| prompt)
    }

    pub async fn clear(&mut self) -> Result<String> {
        self.ensure_writable_workspace("/clear")?;
        self.refresh_binding().await?;
        let id = uuid::Uuid::new_v4().to_string();
        // Everything fallible runs before the commit: the target hooks are
        // preflighted while the old conversation still owns the lifecycle.
        let configuration = if self.lifecycle_owned {
            let context = self.hook_service_context();
            Some(deepseek_code_core::services::lifecycle_events::prepare_new_configuration(
                &context, &self.workspace,
            )?)
        } else {
            None
        };
        // Read under the old id, before the commit below.
        let mut state = (*self.binding.read().context("Missing session binding")?).clone();
        let next=self.selected_session()?.clear_with_provider(&id, &state, configuration.as_ref()).context("Clear did not apply")?;
        state.generation=1;
        let target=deepseek_code_core::native_engine::session_binding::SessionBinding::default();
        let policy=self.store.db.request_recording_policy(&self.id);
        if let Some(policy)=policy { next.set_recording_policy(policy); }
        let next_store = SessionStore::new(Arc::new(next.scoped_stores()));
        target.track_session(next);
        target.install(state)?;
        self.reset_local_mcp().await?;
        self.end_hooks("clear").await;
        self.binding = target.initialized()?;
        self.real_providers = Some(self.binding_state().providers.clone());
        self.providers.lock().await.binding = target;
        self.store = next_store;
        self.id = id.clone();
        self.waiting_for_continue
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.replace_coordination().await;
        if configuration.is_some() {
            self.finish_committed_start_hooks("clear").await;
        }
        Ok(id)
    }

    pub(super) fn prepare_resumed_binding(
        &self,
        shard: &deepseek_code_core::db::session_store::SessionDb,
        state: deepseek_code_core::native_engine::session_binding::BindingSnapshot,
    ) -> Result<deepseek_code_core::native_engine::session_binding::ActiveBinding> {
        let target = if self.id == shard.id() && !self.is_missing_workspace() {
            (*self.binding).clone()
        } else {
            Default::default()
        };
        target.track_session(shard.clone());
        target.restore(state)?;
        target.initialized()
    }

    /// Validate the project and provider before replacing the current session.
    pub async fn resume_saved(&mut self, paths: &RuntimePaths, id: &str) -> Result<()> {
        let (shard, saved, inspection) = self
            .store
            .db
            .resume_code_for_inspection(id)
            .map_err(|error| crate::session_trust::diagnose(&self.store.db, paths, id, error))?;
        match inspection {
            deepseek_code_core::db::session_store::ResumedWorkspace::Available(workspace) => {
                self.resume_saved_available(paths, id, shard, saved, workspace)
                    .await
            }
            deepseek_code_core::db::session_store::ResumedWorkspace::Missing {
                path,
                missing_path,
                reason,
            } => {
                self.resume_saved_missing(paths, id, shard, saved, path, missing_path, reason)
                    .await
            }
        }
    }

    pub(super) async fn resume_saved_available(
        &mut self,
        paths: &RuntimePaths,
        id: &str,
        shard: deepseek_code_core::db::session_store::SessionDb,
        saved: deepseek_code_core::db::conversation_repo::ConversationRow,
        workspace: std::path::PathBuf,
    ) -> Result<()> {
        let model = saved.model.context("Saved session has no model")?;
        let provider_id = saved.provider.context("Saved session has no provider")?;
        let row = shard.observe_provider()?;
        let state = self.binding_state();
        let display_only = self.is_missing_workspace() || state.observation_only;
        let changing_provider = provider_id != state.provider_id;
        // A display snapshot may contain a force-enabled provider or a synthetic
        // empty-URL placeholder. It must never become a writable binding: reload
        // the saved catalog, or resolve from providers that were genuinely
        // writable, and validate the saved selection against that catalog.
        let reload_catalog = changing_provider
            || (id != self.id && self.has_saved_providers)
            || (display_only && self.has_saved_providers);
        let candidate = if let Some(live) = crate::worker_binding::resident(paths, id, &row).await? {
            live
        } else {
            let selected = if reload_catalog {
                let current = self.selected_provider().await?;
                crate::interactive_config::select_saved(paths, &provider_id, &model,
                    self.startup_provider.as_ref().map(|owner| (owner, &current.provider)))
                    .context("Saved provider/model is unavailable; current session retained")?
            } else if display_only {
                let providers = match self.real_providers.clone() {
                    Some(providers) => providers,
                    None => crate::interactive_config::select_saved(paths, &provider_id, &model, None)
                        .context("Saved provider/model is unavailable; current session retained")?
                        .providers,
                };
                writable_selection(providers, &provider_id, &model)
                    .context("Saved provider/model is unavailable; current session retained")?
            } else {
                Selection { providers: state.providers.clone(), provider_id, model }
            };
            crate::worker_binding::snapshot(paths, selected, self.owns_startup_transport() && !changing_provider)?
        };
        let lifecycle_owned = self.host_lifecycle_owned || self.lifecycle_owned;
        // As in the reference CLI, the resumed conversation keeps the mode in use.
        let mode = self.permissions.get_mode();
        // Everything fallible runs before the commit. The target's permission
        // write used to run after self.id changed, so a failure left the Session
        // pointing at a conversation with no registry row; it now runs first.
        let prepared = if lifecycle_owned {
            Some(self.prepare_start_hooks(id, &workspace).await?)
        } else {
            None
        };
        let policy = self.store.db.request_recording_policy(&self.id);
        // SessionEnd can wait on a hook while another frontend changes the target.
        // Validate a separate populated handle before changing any live reference.
        self.end_hooks("other").await;
        let admission = async {
            let guard = shard.hold_incarnation()?;
            let (_, admitted_workspace) = shard.code_selection()
                .map_err(|error| crate::session_trust::diagnose(&self.store.db, paths, id, error))?;
            let prepared = if lifecycle_owned && workspace != admitted_workspace {
                Some(self.prepare_start_hooks(id, &admitted_workspace).await?)
            } else {
                prepared
            };
            let state = crate::worker_binding::observe_row(paths, &shard, candidate).await?;
            if mode != PermissionMode::PlanMode && !state.observation_only {
                deepseek_code_core::services::memory_files::initialize_startup_indexes(
                    &self.hook_service_context(), &shard,
                )?;
            }
            let target = self.prepare_resumed_binding(&shard, state)?;
            if deepseek_code_core::super_agent::role::load(&shard, id)?.is_router() {
                let (_, restored) = self
                    .permissions
                    .configure_router(shard.clone(), self.launch_tool_rules.clone())?;
                if let Some(restored) = restored {
                    self.permissions.set_mode(
                        if restored == PermissionMode::BypassPermissions && !self.bypass_available {
                            PermissionMode::AskPermissions
                        } else {
                            restored
                        },
                    );
                }
            } else {
                deepseek_code_core::services::session_permission_mode::set(
                    &shard,
                    id,
                    &self.permissions,
                    mode,
                )?;
            }
            Ok::<_, anyhow::Error>((target, guard, admitted_workspace, prepared))
        }.await;
        let (target, guard, workspace, prepared) = match admission {
            Ok(admitted) => admitted,
            Err(error) => {
                if lifecycle_owned && !self.is_missing_workspace() {
                    self.finish_committed_start_hooks("resume").await;
                }
                return Err(error.context("Resume did not apply; current session retained"));
            }
        };
        if self.id != id { self.reset_local_mcp().await?; }
        {
            let mut manager = self.providers.lock().await;
            manager.binding = (*target).clone();
            self.binding = target;
            self.has_saved_providers |= reload_catalog;
            if changing_provider || self.id != id { self.startup_provider = None; }
        }
        self.workspace = workspace;
        if let Some(monitor) = self.engine.resource_monitor() {
            monitor.update_workspace(self.workspace.clone());
        }
        self.auto_route = false;
        self.missing_workspace = None;
        self.real_providers = Some(self.binding_state().providers.clone());
        if let Some(policy) = policy {
            shard.set_recording_policy(policy);
        }
        self.store = SessionStore::new(Arc::new(shard.scoped_stores()));
        self.id = id.to_owned();
        drop(guard);
        self.waiting_for_continue
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.replace_coordination().await;
        if prepared == Some(true) {
            self.finish_committed_start_hooks("resume").await;
        }
        Ok(())
    }

    /// Open a saved conversation for inspection without touching its directory,
    /// hooks, permission mode or database.
    pub(super) async fn resume_saved_missing(
        &mut self,
        paths: &RuntimePaths,
        id: &str,
        shard: deepseek_code_core::db::session_store::SessionDb,
        saved: deepseek_code_core::db::conversation_repo::ConversationRow,
        path: std::path::PathBuf,
        missing_path: std::path::PathBuf,
        reason: String,
    ) -> Result<()> {
        let provider_id = saved
            .provider
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| self.binding_state().provider_id.clone());
        let model = saved
            .model
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| self.binding_state().model.clone());
        // Keep the last genuine writable catalog before entering display mode.
        if !self.is_missing_workspace() && !self.binding_state().observation_only {
            self.real_providers = Some(self.binding_state().providers.clone());
        }
        let saved_selection =
            crate::interactive_config::select_saved(paths, &provider_id, &model, None);
        let providers = match saved_selection {
            Ok(selection) => {
                // The catalog read from configuration is genuinely writable.
                self.real_providers = Some(selection.providers.clone());
                selection.providers
            }
            Err(_) => self
                .real_providers
                .clone()
                .unwrap_or_else(|| self.binding_state().providers.clone()),
        };
        let state = crate::worker_binding::display_snapshot(providers, &provider_id, &model);
        // No SessionEnd runs against the missing folder. The lifecycle host
        // decision is retained for the next available resume.
        self.host_lifecycle_owned |= self.lifecycle_owned;
        let lifecycle_owned = self.host_lifecycle_owned;
        self.end_hooks("other").await;
        let admission = async {
            let guard = shard.hold_incarnation()?;
            let (_, admitted) = shard
                .code_selection_for_inspection()
                .map_err(|error| crate::session_trust::diagnose(&self.store.db, paths, id, error))?;
            if matches!(
                admitted,
                deepseek_code_core::db::session_store::ResumedWorkspace::Available(_)
            ) {
                anyhow::bail!("The saved directory is available again; retry /resume");
            }
            let target =
                deepseek_code_core::native_engine::session_binding::SessionBinding::default();
            target.track_session(shard.clone());
            target.install(state)?;
            Ok::<_, anyhow::Error>((target.initialized()?, guard))
        }
        .await;
        let (target, guard) = match admission {
            Ok(admitted) => admitted,
            Err(error) => {
                // The current conversation is still valid; restore hooks only
                // when its own workspace is usable.
                if lifecycle_owned && !self.is_missing_workspace() {
                    self.finish_committed_start_hooks("resume").await;
                }
                return Err(error.context("Resume did not apply; current session retained"));
            }
        };
        if self.id != id { self.reset_local_mcp().await?; }
        self.providers.lock().await.binding = (*target).clone();
        self.binding = target;
        self.workspace = path.clone();
        if let Some(monitor) = self.engine.resource_monitor() {
            monitor.update_workspace(self.paths.data_dir.clone());
        }
        self.missing_workspace = Some(MissingWorkspace {
            path,
            missing_path,
            reason,
        });
        self.auto_route = false;
        self.startup_provider = None;
        self.store = SessionStore::new(Arc::new(shard.scoped_stores()));
        self.id = id.to_owned();
        drop(guard);
        self.waiting_for_continue
            .store(true, std::sync::atomic::Ordering::Relaxed);
        // Close the previous incarnation, but never register the missing folder.
        // The launch context stays for the next writable resume.
        self.close_coordination().await;
        Ok(())
    }

    /// A separate engine on the same providers, for side requests such as
    /// naming the session's topic while a turn runs.
    pub fn side_engine(&self) -> NativeEngine {
        runtime::create_engine(
            &self.paths,
            self.store.db.clone(),
            self.providers.clone(),
            self.permissions.clone(),
            Arc::new(FileCache::new()),
        )
    }

    pub async fn branch_saved(&mut self, paths: &RuntimePaths, title: &str) -> Result<String> {
        self.ensure_writable_workspace("/branch")?;
        anyhow::ensure!(
            title.chars().count() <= 200,
            "Session titles must be at most 200 characters"
        );
        let id = self.store.fork(&self.id)?;
        crate::session_commands::copy_settings(&self.store.db, &self.id, &id)?;
        if !title.is_empty() {
            self.store.db.rename_session(&id,title)?;
        }
        self.resume_saved(paths, &id).await?;
        Ok(id)
    }

    pub(crate) fn is_missing_workspace(&self) -> bool {
        self.missing_workspace.is_some()
    }

    pub(crate) fn missing_workspace(&self) -> Option<&MissingWorkspace> {
        self.missing_workspace.as_ref()
    }

    pub(crate) fn excluded_folders_notice(&self) -> Result<Option<String>> {
        let folders = self.selected_session()?.excluded_project_folders()?;
        if folders.is_empty() {
            return Ok(None);
        }
        let paths = folders
            .iter()
            .map(|path| terminal_safe(path))
            .collect::<Vec<_>>()
            .join("\n  ");
        Ok(Some(format!(
            "\x1b[33mWarning: saved folders excluded from this session (missing at launch):\n  {paths}\nProject settings are unchanged.\x1b[0m"
        )))
    }

    /// The full read-only banner shown after opening or switching to a session
    /// whose saved directory no longer exists.
    pub(crate) fn missing_workspace_banner_notice(&self) -> Option<String> {
        let missing = self.missing_workspace()?;
        // Multi-folder projects keep their surviving primary as `path`; the
        // banner must name the folder that actually disappeared.
        let shown = if missing.missing_path == missing.path {
            &missing.path
        } else {
            &missing.missing_path
        };
        let plain_missing = missing.reason
            == format!(
                "Directory no longer exists: {}",
                missing.missing_path.display()
            );
        let mut notice = format!(
            "\u{273b} Read-only mode: directory no longer exists ({}).",
            terminal_safe(&shown.to_string_lossy())
        );
        if !plain_missing {
            notice.push_str(&format!("\n  {}", terminal_safe(&missing.reason)));
        }
        notice.push_str("\n  History is available to inspect (Ctrl+O, /history, /export, /copy). Sending prompts and running tools are disabled; use /resume to switch sessions or restore the directory to continue.");
        Some(notice)
    }

    pub(crate) fn missing_workspace_notice(&self, action: &str) -> String {
        match self.missing_workspace() {
            Some(missing) => format!(
                "This session is in read-only mode because {} no longer exists; {action} was not submitted. Inspect history with Ctrl+O, /history, /export, or /copy, or switch sessions with /resume.",
                terminal_safe(&missing.missing_path.to_string_lossy())
            ),
            None => format!("This session is read-only; {action} was not submitted."),
        }
    }

    /// Defense in depth for every execution or mutation entry point.
    pub(crate) fn ensure_writable_workspace(&self, action: &str) -> Result<()> {
        if self.is_missing_workspace() {
            anyhow::bail!("{}", self.missing_workspace_notice(action));
        }
        Ok(())
    }
}
