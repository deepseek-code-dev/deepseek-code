use super::*;
use deepseek_code_core::db::project_repo::RecoveryTarget;

impl Session {
    pub async fn open(
        cli: &Cli,
        paths: &RuntimePaths,
        selection: Selection,
        resumed_id: Option<&str>,
    ) -> Result<Self> {
        let session = Self::open_with_registration(
            cli,
            paths,
            selection,
            resumed_id,
            crate::local_coordination::RegistrationMode::Automatic,
            None,
        )
        .await?;
        Ok(session)
    }

    /// Open a session and register it according to `mode`.
    ///
    /// A persistent worker host owns its session's only incarnation, so its
    /// `Session` opens with [`crate::local_coordination::RegistrationMode::HostOwned`]
    /// while the host guard registered at startup stands for it.
    pub(crate) async fn open_with_registration(
        cli: &Cli,
        paths: &RuntimePaths,
        selection: Selection,
        resumed_id: Option<&str>,
        mode: crate::local_coordination::RegistrationMode,
        host_binding: Option<&deepseek_code_core::native_engine::session_binding::SessionBinding>,
    ) -> Result<Self> {
        Self::open_with_registration_inner(
            cli,
            paths,
            selection,
            resumed_id,
            mode,
            host_binding,
            false,
            McpHost::Local,
        )
        .await
        .map(|mut session| {
            session.startup_wal = Default::default();
            session
        })
    }

    /// Startup is over. Closing the session file checkpoints it, which the
    /// prompt does not wait for.
    pub(crate) fn finish_startup(&mut self) {
        if let Some(wal) = self.startup_wal.get_mut().unwrap().take() {
            std::thread::spawn(move || drop(wal));
        }
    }

    /// Interactive startup may open a saved session whose directory is gone.
    pub(crate) async fn open_interactive(
        cli: &Cli,
        paths: &RuntimePaths,
        selection: Selection,
        resumed_id: Option<&str>,
    ) -> Result<Self> {
        Self::open_with_registration_inner(
            cli,
            paths,
            selection,
            resumed_id,
            crate::local_coordination::RegistrationMode::Automatic,
            None,
            !cli.fork_session,
            if Self::local_vault(paths) {
                McpHost::Local
            } else {
                McpHost::RemoteWorker
            },
        )
        .await
    }

    pub(super) fn local_vault(paths: &RuntimePaths) -> bool {
        std::env::var_os(crate::remote_host::HOST_ENV).is_none()
            && std::env::var_os(deepseek_code_core::services::background_sessions::CONTROL_ENV)
                .is_none()
            && deepseek_code_vault::Vault::frontend(&paths.data_dir)
                .is_ok_and(|vault| vault.available_to_frontend())
    }

    /// Keep the unlocked key in this terminal. Move subsequent foreground turns
    /// to the local engine, not the persistent worker or its control directory.
    pub(crate) fn attach_vault_frontend(&mut self) {
        if self.uses_worker() && Self::local_vault(&self.paths) {
            let manager = Arc::new(McpServerManager::new(self.paths.data_dir.join("mcp-servers.json")));
            self.engine.set_mcp_registry(Arc::new(
                McpToolRegistry::new(manager.clone())
                    .with_ide(self.ide.clone())
                    .with_sdk(self.sdk_mcp.clone()),
            ));
            self.mcp = Some(manager);
        }
    }

    pub(crate) async fn open_with_registration_inner(
        cli: &Cli,
        paths: &RuntimePaths,
        mut selection: Selection,
        resumed_id: Option<&str>,
        mode: crate::local_coordination::RegistrationMode,
        host_binding: Option<&deepseek_code_core::native_engine::session_binding::SessionBinding>,
        allow_missing_workspace: bool,
        host: McpHost<'_>,
    ) -> Result<Self> {
        anyhow::ensure!(
            !cli.fork_session || resumed_id.is_some(),
            "--fork-session requires --resume or --continue"
        );
        let launch_rules = crate::launch_permissions::rules(cli)?;
        let request_launch = RequestLaunch::try_from(cli)?;
        deepseek_code_core::config::OrchestrationConfig::init_global()?;
        let db = paths.open_database()?;
        let store = SessionStore::new(db.clone());
        let mut missing_workspace = None;
        let mut resumed_row = None;
        let mut enter_original = false;
        let id = if let Some(id) = resumed_id {
            if allow_missing_workspace {
                let (_, row, workspace) = store
                    .db
                    .resume_code_for_inspection(id)
                    .map_err(|error| crate::session_trust::diagnose(&store.db, paths, id, error))?;
                if let deepseek_code_core::db::session_store::ResumedWorkspace::Missing {
                    path,
                    missing_path,
                    reason,
                } = workspace
                {
                    anyhow::ensure!(
                        !cli.fork_session,
                        "--fork-session requires an existing workspace directory"
                    );
                    missing_workspace = Some(MissingWorkspace {
                        path,
                        missing_path,
                        reason,
                    });
                }
                resumed_row = Some(row);
            } else {
                store
                    .resume(id)
                    .map_err(|error| crate::session_trust::diagnose(&store.db, paths, id, error))?;
            }
            id.to_owned()
        } else {
            let workspace = std::env::current_dir()?;
            let id = cli
                .session_id
                .clone()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            if allow_missing_workspace {
                let session = if crate::terminal::picker::available() {
                    store.db.create_interactive_code_session_with_recovery(
                        &workspace,
                        &selection.model,
                        &selection.provider_id,
                        &id,
                        |plan| {
                            let target = crate::startup_prompts::confirm_workspace_recovery(plan)?;
                            enter_original = plan.can_create_new_project()
                                && target == RecoveryTarget::Original;
                            Ok(target)
                        },
                    )
                } else {
                    store.db.create_interactive_code_session(
                        &workspace,
                        &selection.model,
                        &selection.provider_id,
                        &id,
                    )
                };
                session.map(|session| session.id().to_owned())
            } else {
                store.create_with_id(&workspace, &selection.model, &selection.provider_id, &id)
            }
            .context("Creating CLI session")?
        };
        let id = if cli.fork_session {
            store.fork(&id)?
        } else {
            id
        };
        // Startup saves a handful of settings, one transaction each.
        let selected = store.db.open_session(&id)?;
        let startup_wal = match missing_workspace {
            None => selected.hold_wal(),
            Some(_) => None,
        };
        if resumed_id.is_none() && cli.effort.is_none() {
            crate::config::apply_default_effort(paths, &selected)?;
        }
        if missing_workspace.is_none() {
            store
                .db
                .set_request_recording_policy(&id, cli.record_requests, cli.full_access)?;
        }
        let internal_worker = deepseek_code_core::services::background_sessions::worker_directory(
            &paths.data_dir,
            &id,
        )?
        .is_some();
        let auto_route = if missing_workspace.is_some() {
            false
        } else if internal_worker {
            std::env::var("DEEPSEEK_CODE_WORKER_AUTO_ROUTE").as_deref() == Ok("true")
        } else {
            cli.auto_route
        };
        // Compare after config::select resolves qualification, aliases and [1m].
        let workflow_snapshot = cli
            .worker_model_snapshot
            .as_deref()
            .and_then(|s| s.split_once("::"))
            == Some((selection.provider_id.as_str(), selection.model.as_str()));
        if host_binding.is_none() && (internal_worker || workflow_snapshot) {
            selection.apply_worker_model_snapshot(workflow_snapshot)?;
        }
        // The role is durable per session; an explicit --role on a resume
        // updates it, otherwise the stored role is kept. A missing directory
        // is read-only, so its session row is never changed.
        if let Some(role) = cli.role {
            if missing_workspace.is_none() {
                deepseek_code_core::super_agent::role::set(&selected, &id, role.into())?;
            }
        }
        let workspace = match missing_workspace.as_ref() {
            Some(missing) => missing.path.clone(),
            None => store
                .workspace(&id, &paths.data_dir.join("data/workspaces"))
                .map_err(|error| crate::session_trust::diagnose(&store.db, paths, &id, error))?,
        };
        // Switch only after publishing and resolving the verified workspace.
        if enter_original {
            std::env::set_current_dir(&workspace).context("Cannot enter the original project")?;
        }
        let permissions = runtime::default_permissions();
        permissions
            .set_plan_launch_permissions(cli.allow_dangerously_skip_permissions, cli.full_access);
        let loaded = if missing_workspace.is_some() {
            deepseek_code_core::services::permission_updates::LoadedPermissions::default()
        } else {
            deepseek_code_core::services::permission_updates::load_settings(
                &paths.data_dir,
                &workspace,
                true,
            )?
        };
        // A fresh session has the role just chosen by its launcher. Only a
        // resumed session without an explicit role needs a shard read.
        let router = missing_workspace.is_none()
            && match cli.role {
                Some(role) => matches!(role, crate::args::RoleArg::Router),
                None if resumed_id.is_some() => {
                    deepseek_code_core::super_agent::role::load(&selected, &id)?.is_router()
                }
                None => false,
            };
        let (flags, router_mode) = if router {
            permissions.configure_router(selected.clone(), launch_rules.clone())?
        } else {
            (launch_rules.clone(), None)
        };
        loaded.apply(&permissions, &id, flags)?;
        if missing_workspace.is_none() {
            if let Some(crate::args::Commands::Agent { agent_type, .. }) = &cli.command {
                let definition = deepseek_code_core::services::agents::resolve(
                    &crate::services::context(paths)?,
                    agent_type,
                )?;
                deepseek_code_core::services::agents::bind(&store.db, &id, &definition)?;
            }
        }
        let selected_mode = match cli.permission_mode {
            PermissionModeArg::Ask => PermissionMode::AskPermissions,
            PermissionModeArg::AcceptEdits => PermissionMode::AcceptEdits,
            PermissionModeArg::Plan => PermissionMode::PlanMode,
            PermissionModeArg::Bypass => PermissionMode::BypassPermissions,
            PermissionModeArg::DontAsk => PermissionMode::DontAsk,
            PermissionModeArg::Auto => PermissionMode::Auto,
        };
        // A default launch must not overwrite the stored mode of a resumed
        // session; only flags that change authority explicitly do.
        let explicit_mode = cli.permission_mode_explicit
            || cli.dangerously_skip_permissions
            || cli.full_access;
        // Clear what exited processes left behind, so a crash cannot block this resume.
        let settled = if internal_worker || missing_workspace.is_some() {
            None
        } else {
            deepseek_code_core::services::session_worker::settle_session(&paths.data_dir, &id).ok()
        };
        // A direct print/json run leaves no worker job; settle its abandoned turn
        // so the resumed screen reports an interruption instead of a live turn.
        if resumed_id.is_some() && !internal_worker && missing_workspace.is_none() {
            let interrupted = settle_abandoned_turns(paths, &store, &id);
            if !interrupted.is_empty() {
                eprintln!(
                    "Recovered interrupted turn state; the previous request was not replayed and will not be rerun automatically."
                );
            }
        }
        let active_job = if internal_worker || missing_workspace.is_some() {
            None
        } else if let Some(settled) = settled {
            settled.active
        } else {
            deepseek_code_core::services::background_sessions::executing_in(&paths.data_dir, &id)?
                .into_iter()
                .find(|job| {
                    job.session_id == id
                        && matches!(job.status.as_str(), "starting" | "running" | "unresponsive")
                })
        };
        if let Some(job) = &active_job {
            anyhow::ensure!(cli.allowed_tools.is_empty() && cli.disallowed_tools.is_empty(), "This session has active background work; attach without launch tool rules, or stop the worker before changing them");
            anyhow::ensure!(!explicit_mode, "This session has active background work; resume without an explicit permission mode and use /tasks attach {} to change its mode", job.id);
        }
        let selected_mode = if missing_workspace.is_some() {
            PermissionMode::AskPermissions
        } else if explicit_mode {
            selected_mode
        } else {
            match router_mode {
                Some(mode) => Some(mode),
                None => {
                    deepseek_code_core::services::session_permission_mode::load(&selected, &id)?
                }
            }
                .filter(|mode| *mode != PermissionMode::BypassPermissions)
                .unwrap_or(selected_mode)
        };
        if missing_workspace.is_none() && selected_mode == PermissionMode::Auto {
            let provider = selection
                .providers
                .iter()
                .find(|p| p.id == selection.provider_id)
                .context("Main provider unavailable")?;
            let model =
                deepseek_code_core::native_engine::provider_manager::resolve_model_selection(
                    &provider.models,
                    &selection.model,
                )
                .context("Main model unavailable")?;
            let configured = deepseek_code_core::native_engine::auto_permissions::configured(
                &crate::services::context(paths)?,
                &deepseek_code_core::native_engine::provider_manager::ResolvedProvider {
                    provider: provider.clone(),
                    model,
                },
            );
            if let Err(error) = configured {
                // Auto is deterministic for known local work and only needs the
                // classifier for unknown tools. Keep the mode usable and let
                // those tools fall back to manual approval instead.
                eprintln!(
                    "Auto classifier is unavailable ({error:#}); unknown tools will require manual approval."
                );
            }
        }
        if missing_workspace.is_none() {
            if active_job.is_some() || router {
                permissions.set_mode(selected_mode);
            } else {
                deepseek_code_core::services::session_permission_mode::set(
                    &selected,
                    &id,
                    &permissions,
                    selected_mode,
                )?;
            }
        }
        if router && resumed_id.is_none() {
            permissions.own_router_policy(&selected, &Arc::new(selected.acquire_execution()?))?;
        }
        let binding_requester = uuid::Uuid::new_v4().to_string();
        let mut launch_binding_rejected = false;
        let mut took_launch_selection = false;
        // The launch selection is a real provider catalog even when the
        // workspace is missing; the display snapshot below mutates only a clone.
        let launch_providers = selection.providers.clone();
        let display_only = missing_workspace.as_ref().map(|_| {
            let saved = resumed_row.as_ref();
            let provider_id = saved
                .and_then(|row| row.provider.clone())
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| selection.provider_id.clone());
            let model = saved
                .and_then(|row| row.model.clone())
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| selection.model.clone());
            crate::worker_binding::display_snapshot(
                selection.providers.clone(),
                &provider_id,
                &model,
            )
        });
        let binding = if let Some(state) = display_only {
            let binding =
                deepseek_code_core::native_engine::session_binding::SessionBinding::default();
            binding.install(state)?;
            binding
        } else {
            match host_binding {
                Some(binding) => binding.clone(),
                None => {
                    let mut snapshot = crate::worker_binding::snapshot(paths, selection, true)?;
                    let admitted = internal_worker
                        .then(|| {
                            std::env::var(
                                deepseek_code_core::services::background_sessions::WORKER_GENERATION_ENV,
                            )
                            .ok()
                        })
                        .flatten();
                    if let Some(admitted) = admitted {
                        // This foreground execution is part of its submitting session.
                        // Starting the single-turn process must not change its binding.
                        let (owner, version) = admitted
                            .split_once(':')
                            .context("Invalid worker generation")?;
                        anyhow::ensure!(owner == id, "Worker generation belongs to another session");
                        snapshot.generation = version.parse()?;
                        let admitted = store.db.observed_binding(&id)?;
                        anyhow::ensure!(
                            admitted.generation == snapshot.generation
                                && admitted.pending.is_none()
                                && admitted.provider == snapshot.provider_id
                                && admitted.model == snapshot.model,
                            "One-shot admission no longer owns this binding"
                        );
                        if admitted.generation != 0 || admitted.digest.is_some() {
                            snapshot = crate::worker_binding::restore_observed(
                                paths, &admitted, snapshot,
                            )?;
                        }
                    } else if internal_worker || mode == crate::local_coordination::RegistrationMode::HostOwned {
                        snapshot = crate::worker_binding::observe_worker(paths, &store.db, &id, None, || Ok(snapshot)).await?;
                    } else {
                        if cli.observes_binding(resumed_id.is_some()) {
                            snapshot = crate::worker_binding::observe(paths, &store.db, &id, snapshot).await?;
                            if cli.binding_generation.is_some_and(|generation| generation != snapshot.generation) {
                                eprintln!("Session binding changed before admission; using the current binding.");
                            }
                        } else {
                            let expected = if resumed_id.is_some() && !cli.fork_session {
                                cli.observed_generation.unwrap_or(0)
                            } else {
                                0
                            };
                            took_launch_selection = crate::worker_binding::commit(
                                &paths.data_dir,
                                &store.db,
                                &id,
                                expected,
                                &mut snapshot,
                                &binding_requester,
                                None,
                            )
                            .await?;
                            launch_binding_rejected = !took_launch_selection;
                        }
                    }
                    let binding =
                        deepseek_code_core::native_engine::session_binding::SessionBinding::default();
                    binding.install(snapshot)?;
                    binding
                }
            }
        };
        let store = SessionStore::new(Arc::new(selected.scoped_stores()));
        let inputs_before_wait = store.db.last_inputs(&id).map_or(i64::MAX, |(last, _)| last);
        binding.track_session(selected);
        let mut manager =
            ProviderManager::in_memory(Vec::new(), paths.layout().config_file("providers.json"));
        manager.binding = binding.clone();

        let providers = Arc::new(Mutex::new(manager));
        let (mcp, mcp_ready, mcp_gate) = match host {
            McpHost::Local => (Some(Arc::new(McpServerManager::new(paths.data_dir.join("mcp-servers.json")))), Arc::default(), Arc::default()),
            McpHost::RemoteWorker => (None, Arc::default(), Arc::default()),
            McpHost::Resident(worker) => (Some(worker.manager.clone()), worker.ready.clone(), worker.gate.clone()),
        };
        let ide = Arc::new(deepseek_code_core::services::ide::IdeClient::default());
        let sdk_mcp = Arc::new(deepseek_code_core::mcp::sdk::Runtime::default());
        let engine = runtime::create_engine(
            paths,
            db,
            providers.clone(),
            permissions.clone(),
            Arc::new(FileCache::new()),
        );
        let engine = match &mcp {
            Some(manager) => engine.with_mcp_registry(Arc::new(McpToolRegistry::new(manager.clone()).with_ide(ide.clone()).with_sdk(sdk_mcp.clone()))),
            None => engine,
        }
        .with_skills_manager(Arc::new(Mutex::new(
            deepseek_code_core::skills::SkillsManager::with_path(paths.data_dir.join("skills")),
        )))
        // One in-process monitor per executing session. Utility subcommands
        // never open a Session and therefore never sample. A missing directory
        // is not sampled on disk; a later writable resume updates the path.
        .with_resource_monitor(ResourceMonitor::start(
            ResourceMonitorConfig::load(&paths.data_dir),
            if missing_workspace.is_some() {
                paths.data_dir.clone()
            } else {
                workspace.clone()
            },
            paths.data_dir.clone(),
        ));
        // Registration is a separate step: it waits until startup options chose
        // the final workspace, so a failed startup publishes no incarnation.
        let binding = binding.initialized()?;
        let real_providers = Some(if missing_workspace.is_some() {
            launch_providers
        } else {
            binding.snapshot().providers.clone()
        });
        let startup_provider=took_launch_selection.then(|| crate::config::StartupProvider::new(&binding.snapshot().provider_id,cli));
        Ok(Self {
            startup_wal: startup_wal.into(),
            binding_requester,
            request_launch: std::sync::Mutex::new(request_launch),
            launch_binding_rejected,
            waiting_for_continue: std::sync::atomic::AtomicBool::new(resumed_id.is_some()),
            inputs_before_wait: std::sync::atomic::AtomicI64::new(inputs_before_wait),
            replayed_peer_notices: Default::default(),
            run_model_requests: Default::default(),
            run_turns: Default::default(),
            run_reported_requests: Default::default(),
            defer_json_result: Default::default(),
            pending_json_result: Default::default(),
            background_counts: Default::default(),
            binding,
            idle_launch: None,
            pending_suggestion: Default::default(),
            initial_hook_message: None,
            pending_initial_prompt: None,
            permissions,
            launch_tool_rules: launch_rules,
            ide,
            paths: paths.clone(),
            id,
            store,
            engine,
            mcp,
            mcp_ready,
            mcp_gate,
            mcp_client: Default::default(),
            extension_watch: Mutex::new(None),
            startup_provider,
            has_saved_providers: paths.layout().config_file("config.json").is_file()
                || paths.layout().config_file("providers.json").is_file(),
            real_providers,
            providers,
            workspace,
            missing_workspace,
            auto_route,
            bypass_available: cli.allow_dangerously_skip_permissions,
            full_access: cli.full_access,
            sdk_permissions: None,
            sdk_interrupt: None,
            sdk_content: None,
            goal_turn: Default::default(),
            sdk_steered_replays: Default::default(),
            sdk_overrides: Default::default(),
            sdk_hooks: None,
            sdk_mcp,
            sdk_mcp_transport: None,
            lifecycle_owned: false,
            host_lifecycle_owned: false,
            local_vault_input: false,
            worker_vault_hint: None,
            remote_relay: Default::default(),
            coordination: None,
            coordination_context: None,
            coordination_mode: mode,
        })
    }
}
