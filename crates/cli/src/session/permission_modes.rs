use super::*;

impl Session {
    pub fn permission_mode(&self) -> &'static str {
        if self.is_missing_workspace() {
            return "read-only";
        }
        match self.permissions.get_mode() {
            PermissionMode::AskPermissions => "ask",
            PermissionMode::AcceptEdits => "accept-edits",
            PermissionMode::PlanMode => "plan",
            PermissionMode::BypassPermissions => "bypass",
            PermissionMode::DontAsk => "dont-ask",
            PermissionMode::Auto => "auto",
        }
    }

    /// As in the reference CLI: ask, accept edits, plan, bypass (when the
    /// launch allows it), auto, then ask again.
    pub fn next_permission_mode(&self) -> &'static str {
        next_mode(self.permission_mode(), self.bypass_available)
    }

    pub async fn cycle_permission_mode(&self) -> Result<&'static str> {
        self.ensure_writable_workspace("permission mode changes")?;
        // Auto mode needs its classifier; without one the cycle goes on to ask.
        if self
            .set_permission_mode(self.next_permission_mode())
            .await
            .is_err()
        {
            self.set_permission_mode("ask").await?;
        }
        Ok(self.permission_mode())
    }

    pub(crate) async fn check_host_shell_permission(
        &self,
        input: &Value,
        user_prompt: &str,
        interactive: bool,
        hooks: &deepseek_code_core::services::tool_hooks::HookRunner,
        tool_use_id: &str,
    ) -> Result<deepseek_code_core::permissions::PermissionResult> {
        let context = crate::services::context(&self.paths)?;
        let provider = self.selected_provider().await?;
        let mut history = self
            .store
            .model_history(&self.id, &provider.provider.api_format)?;
        history.push(json!({"role":"user","content":user_prompt}));
        let tool = deepseek_code_core::permissions::PermissionContext {
            mcp_read_only: false,
            tool_name: "Bash".into(),
            tool_input: input.clone(),
            conversation_id: self.id.clone(),
            user_id: None,
            workspace_path: Some(self.workspace.to_string_lossy().into_owned()),
        };
        let authorization = deepseek_code_core::native_engine::auto_permissions::authorize(
            &context,
            &self.permissions,
            &tool,
            &provider,
            &history,
            interactive,
        )
        .await
        .with_denial_hook(Some(hooks), &tool, tool_use_id)
        .await;
        Ok(authorization.result)
    }

    /// Whether an approval can offer "switch to auto mode": only once auto
    /// permissions are configured, never as a way to enable them.
    pub async fn auto_mode_available(&self) -> bool {
        if self.permissions.get_mode() == PermissionMode::Auto {
            return false;
        }
        let Ok(context) = crate::services::context(&self.paths) else {
            return false;
        };
        match self.selected_provider().await {
            Ok(provider) => {
                deepseek_code_core::native_engine::auto_permissions::configured(&context, &provider)
                    .is_ok()
            }
            Err(_) => false,
        }
    }

    /// Prepare configuration without saving it before the user selects Auto.
    pub(crate) async fn approval_auto_config(
        &self,
    ) -> Result<deepseek_code_core::permissions::auto_config::AutoConfig> {
        use deepseek_code_core::permissions::auto_config::{self, ClassifierSelection};
        let context = crate::services::context(&self.paths)?;
        let mut config = auto_config::load(&context)?;
        // A first-time menu setup must retain a human fallback through the host.
        // Preserve an existing configuration, including an explicit deny policy.
        if context.db.global().setting::<serde_json::Value>(deepseek_code_core::db::session_store::GlobalSetting::MachinePreference(auto_config::KEY))?
            .is_none()
        {
            config.failure_policy = auto_config::FailurePolicy::Manual;
        }
        config.enabled = true;
        config
            .classifier
            .get_or_insert(ClassifierSelection::Current);
        // Auto remains usable without a classifier: unknown tools then fall
        // back to manual approval. Validation happens when the classifier is
        // actually requested, not when the mode is selected.
        Ok(config)
    }

    pub(crate) async fn approval_auto_available(&self) -> bool {
        self.permissions.get_mode() != PermissionMode::Auto
            && self.approval_auto_config().await.is_ok()
    }

    pub async fn set_permission_mode(&self, value: &str) -> Result<()> {
        self.ensure_writable_workspace("permission mode changes")?;
        if deepseek_code_core::services::background_sessions::worker_directory(
            &self.paths.data_dir,
            &self.id,
        )?
        .is_none()
        {
            if let Some(job) =
                deepseek_code_core::services::background_sessions::executing_in_session(&self.paths.data_dir, &self.selected_session()?)?
                    .into_iter()
                    .find(|job| {
                        job.session_id == self.id
                            && matches!(
                                job.status.as_str(),
                                "starting" | "running" | "unresponsive"
                            )
                    })
            {
                anyhow::bail!("This session has active background work; use /tasks attach {} to change its permission mode", job.id);
            }
        }
        let mode = deepseek_code_core::services::session_permission_mode::parse(value)?;
        // Startup already warned for Auto. Persisting the same mode at turn
        // completion isn't another selection, but entering Auto again is.
        if mode == PermissionMode::Auto && self.permissions.get_mode() != mode {
            if let Err(error) = deepseek_code_core::native_engine::auto_permissions::configured(
                &crate::services::context(&self.paths)?,
                &self.selected_provider().await?,
            ) {
                eprintln!(
                    "Auto classifier is unavailable ({error:#}); unknown tools will require manual approval."
                );
            }
        }
        anyhow::ensure!(mode != PermissionMode::BypassPermissions || self.bypass_available, "Bypass permissions mode needs a launch with --dangerously-skip-permissions or --allow-dangerously-skip-permissions");
        deepseek_code_core::services::session_permission_mode::set(
            &self.store.db,
            &self.id,
            &self.permissions,
            mode,
        )?;
        deepseek_code_core::permissions::set_full_access(
            self.full_access && mode == PermissionMode::BypassPermissions,
        );
        Ok(())
    }

    pub(crate) fn activate_router_policy(&self) -> Result<()> {
        let router = self.selected_session()?;
        let lease = Arc::new(router.acquire_execution()?);
        self.permissions
            .configure_router(router.clone(), self.launch_tool_rules.clone())?;
        self.publish_router_permissions(&router, &lease)
    }

    pub(super) fn publish_router_permissions(
        &self,
        router: &deepseek_code_core::db::session_store::SessionDb,
        lease: &Arc<deepseek_code_core::services::session_messages::ExecutionLease>,
    ) -> Result<()> {
        self.permissions
            .own_router_policy_with(router, lease, |flags| {
                deepseek_code_core::services::permission_updates::load_settings(
                    &self.paths.data_dir,
                    &self.workspace,
                    true,
                )?
                .apply(&self.permissions, &self.id, flags)?;
                self.permissions
                    .set_session_rules(&self.id, crate::permission_commands::load(self)?);
                Ok(())
            })
    }

    pub(super) fn apply_settings_permissions(&self, cli: &Cli) -> Result<()> {
        if self.permissions.has_router_policy(&self.id) {
            return Ok(());
        }
        let loaded = deepseek_code_core::services::permission_updates::load_settings(
            &self.paths.data_dir,
            &self.workspace,
            true,
        )?;
        loaded.apply(
            &self.permissions,
            &self.id,
            crate::launch_permissions::rules(cli)?,
        )
    }
}
