use super::*;

impl Session {
    pub(crate) async fn validate_sdk_mcp_servers(&self, names: &[String]) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        // Initialization validates persisted names without starting any process.
        let path = self.paths.data_dir.join("mcp-servers.json");
        match std::fs::read(&path) {
            Ok(bytes) => {
                let config: Value = serde_json::from_slice(&bytes)?;
                if let Some(servers) = config["mcpServers"].as_object() {
                    for (id, server) in servers {
                        let name = server["name"].as_str().unwrap_or(id);
                        anyhow::ensure!(
                            !names.iter().any(|entry| entry == id
                                || entry == name
                                || format!("sdk:{entry}") == *id),
                            "SDK MCP server conflicts with configured server: {name}"
                        );
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        for server in self.local_mcp()?.list_servers_full().await {
            anyhow::ensure!(
                !names.iter().any(|name| name == &server.config.name
                    || name == &server.config.id
                    || format!("sdk:{name}") == server.config.id),
                "SDK MCP server conflicts with configured server: {}",
                server.config.name
            );
        }
        Ok(())
    }

    pub(crate) async fn sdk_models(&self) -> Vec<Value> {
        let providers = self.providers.lock().await;
        let qualify = providers
            .list_providers()
            .iter()
            .filter(|provider| provider.enabled)
            .count()
            > 1;
        let mut models = Vec::new();
        for provider in providers
            .list_providers()
            .iter()
            .filter(|provider| provider.enabled)
        {
            for model in provider.models.iter().filter(|model| model.enabled) {
                let value = if qualify {
                    format!("{}::{}", provider.id, model.id)
                } else {
                    model.id.clone()
                };
                models.push(json!({"value":value,"displayName":model.name,
                    "description":format!("{} / {}",provider.name,model.name)}));
            }
        }
        models
    }

    /// Reference `system/init` message describing this session to SDK clients.
    pub(crate) async fn sdk_init_message(&self) -> Result<Value> {
        let mut tools = deepseek_code_core::tools::get_tool_definitions()
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>();
        tools.extend(
            self.local_mcp()?
                .get_all_tools()
                .await
                .into_iter()
                .map(|tool| format!("mcp__{}__{}", tool.server_name, tool.name)),
        );
        // SDK-hosted servers are listed through the host; their names are already qualified.
        tools.extend(
            self.sdk_mcp
                .tools()
                .await?
                .into_iter()
                .map(|tool| tool.name),
        );
        let skills =
            crate::skill_commands::load_for_workspace(&self.paths, &self.workspace).await?;
        let commands = crate::skill_commands::catalog(&skills)
            .into_iter()
            .map(|(name, _)| name.trim_start_matches('/').to_owned())
            .collect::<Vec<_>>();
        let context = crate::services::context(&self.paths)?;
        let agents = deepseek_code_core::services::agents::list(&context)?
            .into_iter()
            .map(|agent| agent.id)
            .collect::<Vec<_>>();
        Ok(
            json!({"type":"system","subtype":"init","cwd":self.workspace,"session_id":self.id,"tools":tools,
            "mcp_servers":self.sdk_mcp_status().await,"model":self.binding_state().model,
            "permissionMode":crate::sdk_messages::reference_mode(self.permission_mode()),
            "slash_commands":commands,"agents":agents,"apiKeySource":"none",
            "version":env!("CARGO_PKG_VERSION"),"output_style":crate::display_commands::load(self)?.output_style,
            "uuid":uuid::Uuid::new_v4().to_string()}),
        )
    }

    /// Reference MCP server status entries: configured servers plus SDK-hosted ones.
    pub(crate) async fn sdk_mcp_status(&self) -> Vec<Value> {
        let configured = match &self.mcp { Some(manager) => manager.list_servers().await, None => Vec::new() };
        let mut servers = configured.into_iter().map(|server| {
            let status = if !server.enabled { "disabled" } else if server.running { "connected" } else if server.error.is_some() { "failed" } else { "pending" };
            let mut entry = json!({"name":server.name,"status":status,"config":{"type":server.transport_type,"command":server.command,"args":server.args}});
            if let Some(error) = server.error { entry["error"] = json!(error); }
            entry
        }).collect::<Vec<_>>();
        servers.extend(self.sdk_mcp.names().into_iter().map(
            |name| json!({"name":name,"status":"connected","config":{"type":"sdk","name":name}}),
        ));
        servers
    }

    pub(crate) async fn sdk_resolve_model(
        &self,
        name: &str,
    ) -> Result<deepseek_code_core::native_engine::provider_manager::ResolvedProvider> {
        let providers = self.providers.lock().await;
        let state = self.binding_state();
        let (provider, model) = name.split_once("::").unwrap_or((&state.provider_id, name));
        providers
            .resolve_selected(provider, model)
            .context("SDK agent model is not configured")
    }

    pub(crate) async fn sdk_agent_model(
        &self,
        name: &str,
    ) -> Result<deepseek_code_core::native_engine::runtime_agents::AgentModel> {
        let resolved = self.sdk_resolve_model(name).await?;
        Ok(
            deepseek_code_core::native_engine::runtime_agents::AgentModel {
                provider_id: resolved.provider.id,
                model: name
                    .split_once("::")
                    .map_or(name, |(_, model)| model)
                    .to_owned(),
            },
        )
    }

    pub(crate) async fn sdk_set_model(&mut self, name: &str) -> Result<()> {
        self.ensure_writable_workspace("switching providers")?;
        let state = self.binding_state();
        let (provider, model) = name.split_once("::").unwrap_or((&state.provider_id, name));
        // SDK initialization may select an agent implicitly. Do not reload a
        // changed account or recapture the host environment behind its back.
        state
            .resolve(provider, model)
            .context("SDK model is not configured")?;
        let mut next = (*state).clone();
        next.provider_id = provider.to_owned();
        next.model = model.to_owned();
        if provider != state.provider_id {
            next.environment.insert("API_BASE_URL".into(), None);
        }
        self.apply_selection(next, None).await?;
        if provider != state.provider_id {
            self.startup_provider = None;
        }
        Ok(())
    }
    pub fn runtime_status_source(
        &self,
    ) -> deepseek_code_core::services::runtime_status::RuntimeSource {
        deepseek_code_core::services::runtime_status::RuntimeSource {
            mcp: self.mcp.clone(),
            mcp_ready: self.mcp_ready.clone(),
            workspace: self.workspace.clone(),
            data_dir: self.paths.data_dir.clone(),
        }
    }

    pub(crate) fn owns_startup_transport(&self) -> bool {
        self.startup_provider.as_ref().is_some_and(|startup| startup.id == self.binding_state().provider_id)
    }

    /// Only the frontend that admitted these launch arguments may apply their
    /// per-request overrides. Worker turn arguments already belong to a validated admission.
    pub(crate) fn admitted_launch_options<'a>(&self, cli: &'a Cli) -> Option<&'a Cli> {
        self.admits_launch_options().then_some(cli)
    }

    pub(super) fn admits_launch_options(&self) -> bool {
        self.owns_startup_transport()
            || self.coordination_mode == crate::local_coordination::RegistrationMode::HostOwned
    }

    pub(crate) async fn use_worker_binding(&mut self, binding: &deepseek_code_core::native_engine::session_binding::SessionBinding) -> Result<()> {
        binding.track_session(self.selected_session()?);
        self.binding = binding.initialized()?;
        if !self.binding_state().observation_only {
            self.real_providers = Some(self.binding_state().providers.clone());
        }
        self.providers.lock().await.binding = binding.clone();
        Ok(())
    }

    pub(crate) fn selected_session(&self) -> Result<deepseek_code_core::db::session_store::SessionDb> {
        self.binding.selected_session(&self.id)
    }

    pub(crate) fn binding_state(&self) -> Arc<deepseek_code_core::native_engine::session_binding::BindingSnapshot> {
        self.binding.snapshot()
    }

    pub async fn selected_provider(
        &self,
    ) -> Result<deepseek_code_core::native_engine::provider_manager::ResolvedProvider> {
        self.binding.resolve(None)
            .context("Selected provider/model is unavailable")
    }

    /// Independent managed children freeze the parent's effective selection at launch.
    pub(crate) async fn launch_provider(&self) -> Result<deepseek_code_core::native_engine::provider_manager::ResolvedProvider> {
        let provider = self.selected_provider().await?;
        provider.ensure_current()?;
        Ok(provider)
    }

    pub(crate) async fn refresh_binding(&mut self) -> Result<()> {
        let local = self.binding_state();
        let row = self.store.db.observed_binding(&self.id)?;
        if row.generation != local.generation || local.observation_only {
            let state = crate::worker_binding::observe(
                &self.paths,
                &self.store.db,
                &self.id,
                (*local).clone(),
            )
            .await?;
            self.binding.restore(state)?;
            self.startup_provider = None;
        }
        Ok(())
    }

    pub(crate) fn admit_launch_prompt(&self, prompt: &mut String, single: bool) -> Result<()> {
        if self.launch_binding_rejected {
            prompt.clear();
            let message = "Session binding changed before admission; using the current binding. The requested change did not apply (stale generation or pending switch). The launch prompt was not sent.";
            anyhow::ensure!(!single, "{message}");
            eprintln!("{message}");
        }
        Ok(())
    }

    pub(super) async fn publish_selection(
        &mut self,
        mut next: deepseek_code_core::native_engine::session_binding::BindingSnapshot,
        picker_effort: Option<Option<&str>>,
    ) -> Result<()> {
        let expected = self.binding_state().generation;
        if !crate::worker_binding::commit(
            &self.paths.data_dir,
            &self.store.db,
            &self.id,
            expected,
            &mut next,
            &self.binding_requester,
            picker_effort,
        )
        .await?
        {
            self.startup_provider = None;
            self.binding.restore(next).context("Provider change did not apply; the binding changed again during refresh")?;
            anyhow::bail!("Provider binding changed or is pending; refreshed the current selection. Retry the command.");
        }
        self.binding.install(next)
    }

    pub(crate) async fn refresh_model_efforts(
        &mut self,
        provider: &deepseek_code_core::config::ProviderConfig,
    ) -> Result<()> {
        let mut next = (*self.binding_state()).clone();
        if next.observation_only || next.provider_id != provider.id {
            return Ok(());
        }
        let active = next.providers.iter_mut()
            .find(|p| p.id == provider.id)
            .context("Selected provider missing")?;
        let mut changed = false;
        for model in &mut active.models {
            let Some(updated) = provider.models.iter().find(|m| m.id == model.id) else { continue };
            if model.reasoning != updated.reasoning || model.thinking_level_map != updated.thinking_level_map {
                model.reasoning = updated.reasoning;
                model.thinking_level_map.clone_from(&updated.thinking_level_map);
                changed = true;
            }
        }
        if changed {
            self.publish_selection(next, None).await?;
            self.real_providers = Some(self.binding_state().providers.clone());
        }
        Ok(())
    }

    pub(crate) async fn refresh_model_context(
        &mut self,
        provider_id: &str,
        model_id: &str,
        context_window: Option<u32>,
    ) -> Result<()> {
        let state = self.binding_state();
        if state.observation_only || state.provider_id != provider_id || state.model != model_id {
            return Ok(());
        }
        // Keep this session's other model overrides when publishing to the worker.
        let mut next = (*state).clone();
        let model = next
            .providers
            .iter_mut()
            .find(|p| p.id == provider_id)
            .and_then(|p| p.models.iter_mut().find(|m| m.id == model_id))
            .context("Selected model missing")?;
        if model.context_window != context_window {
            model.context_window = context_window;
            self.publish_selection(next, None).await?;
            self.real_providers = Some(self.binding_state().providers.clone());
        }
        Ok(())
    }

    pub async fn set_fast(&mut self, enabled: bool) -> Result<()> {
        let state = self.binding.read().context("Missing session binding")?;
        anyhow::ensure!(
            !state.observation_only,
            "Explicitly select a provider before changing fast mode"
        );
        let mut next = (*state).clone();
        let provider = next
            .providers
            .iter_mut()
            .find(|p| p.id == next.provider_id)
            .context("Selected provider missing")?;
        let selected =
            deepseek_code_core::native_engine::provider_manager::resolve_model_selection(
                &provider.models,
                &next.model,
            )
            .context("Selected model missing")?;
        if selected.fast == enabled {
            // The eligibility check may have yielded to a competing frontend.
            self.refresh_binding().await?;
            anyhow::ensure!(
                self.binding_state().generation == state.generation,
                "Provider binding changed; retry fast mode"
            );
            return Ok(());
        }
        provider
            .models
            .iter_mut()
            .find(|m| m.id == selected.id)
            .context("Selected model missing")?
            .fast = enabled;
        self.publish_selection(next, None).await
    }

    pub async fn reload_plugins(&self) -> Result<()> {
        if !self.uses_worker() && self.mcp_ready.get().is_none() {
            return mcp_owner::reload_plugin_metadata(&self.paths, &self.workspace);
        }
        self.apply_plugin_operation(McpOp::ReloadPlugins).await
    }

    pub async fn switch(&mut self, paths: &RuntimePaths, selection: Selection) -> Result<()> {
        self.ensure_writable_workspace("switching providers")?;
        self.switch_with_effort(paths, Some(selection), None).await
    }

    pub(crate) async fn switch_with_effort(&mut self, paths: &RuntimePaths, selection: Option<Selection>,
        effort: Option<Option<&str>>) -> Result<()> {
        self.ensure_writable_workspace("switching providers")?;
        let Some(selection) = selection else {
            return self.publish_selection((*self.binding_state()).clone(), effort).await;
        };
        let state = crate::worker_binding::snapshot(paths, selection, false)?;
        let saved = crate::session_commands::session_effort(self)?;
        let startup = self.admitted_request_launch().effort;
        let requested = effort.unwrap_or(saved.as_deref().or(startup.as_deref()));
        let policy = state.active()?.effort_policy();
        let effective = policy.resolve(requested);
        // A model switch drops startup overrides. Carry --effort as a session
        // preference only; never persist an automatic fallback as a default.
        let carry = effort.or_else(|| startup.as_deref().filter(|_| saved.is_none()).map(Some));
        self.apply_selection(state, carry).await?;
        if let Some(level) = requested.filter(|_| effective != requested) {
            if self.coordination_mode == crate::local_coordination::RegistrationMode::Automatic {
                command_eprintln!(
                    "{} does not support {level} effort; using {}.",
                    self.binding_state().model, effective.unwrap_or("no reasoning effort")
                );
            }
        }
        self.has_saved_providers |= paths.layout().config_file("config.json").is_file()
            || paths.layout().config_file("providers.json").is_file();
        self.startup_provider = None;
        Ok(())
    }

    pub(super) async fn apply_selection(
        &mut self,
        mut state: deepseek_code_core::native_engine::session_binding::BindingSnapshot,
        effort: Option<Option<&str>>,
    ) -> Result<()> {
        let frontend = self.coordination_mode == crate::local_coordination::RegistrationMode::Automatic;
        if frontend {
            self.publish_selection(state, effort).await?;
        } else {
            state.generation = self.binding.read().map_or(0, |s| s.generation);
            self.binding.install(state)?;
        }
        self.real_providers = Some(self.binding_state().providers.clone());
        self.auto_route = false;
        Ok(())
    }
}
