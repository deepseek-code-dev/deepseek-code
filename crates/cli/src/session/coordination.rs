use super::*;

impl Session {
    pub async fn close(&self) -> Result<()> {
        if let Err(error) = self.store.db.release_binding_requester(&self.binding_requester) {
            eprintln!("Could not release binding notice: {error:#}");
        }
        deepseek_code_core::services::async_hooks::cancel_shared(&self.paths.data_dir, &self.id)
            .await;
        self.close_local_resources().await
    }

    /// Close only this process's resources. A read-only observer must not write
    /// a shared cancel signal for hooks owned by the other worker, so only the
    /// in-process task registry is cancelled here.
    pub async fn close_local(&self) -> Result<()> {
        if let Err(error) = self.store.db.release_binding_requester(&self.binding_requester) {
            eprintln!("Could not release binding notice: {error:#}");
        }
        deepseek_code_core::services::async_hooks::cancel(&self.id).await;
        self.close_local_resources().await
    }

    pub(super) async fn close_local_resources(&self) -> Result<()> {
        self.engine.cancel_turn(&self.id).await;
        self.ide.disconnect().await;
        deepseek_code_core::tools::shutdown_lsp_servers().await;
        let _guard = self.mcp_gate.lock().await;
        if let Some(manager) = &self.mcp { manager.shutdown_all().await?; }
        Ok(())
    }

    /// Close this session's registry incarnation, if any.
    ///
    /// Best effort by design: peer visibility must never turn teardown into a
    /// failure, and a killed process is reported as `Gone` by owner proof.
    pub(crate) async fn close_coordination(&mut self) {
        if let Some(mut guard) = self.coordination.take() {
            let _ = guard.close().await;
        }
    }

    /// Shut the session down and always await registry closure afterwards.
    ///
    /// The shutdown result is preserved, so a caller that reports it still sees
    /// the original error even though the incarnation was released.
    pub(crate) async fn close_owned(&mut self) -> Result<()> {
        let shutdown = self.close().await;
        self.close_coordination().await;
        shutdown
    }

    /// Close this terminal without cancelling another worker's shared hooks.
    pub(crate) async fn close_owned_local(&mut self) -> Result<()> {
        let shutdown = self.close_local().await;
        self.close_coordination().await;
        shutdown
    }

    /// Publish the launch's registry incarnation now that startup succeeded.
    pub(crate) async fn activate_coordination(
        &mut self,
        prepared: crate::local_coordination::PreparedCoordination,
    ) {
        if self.coordination_mode != crate::local_coordination::RegistrationMode::Automatic {
            return;
        }
        if self.is_missing_workspace() {
            // Keep the launch decision, but publish no incarnation for a
            // directory that cannot be the session's working root.
            self.coordination_context = Some(prepared.context);
            self.coordination = None;
            return;
        }
        self.publish_coordination(&prepared).await;
    }

    /// Publish one prepared decision and keep it for the next incarnation.
    pub(super) async fn publish_coordination(
        &mut self,
        prepared: &crate::local_coordination::PreparedCoordination,
    ) {
        self.coordination_context = Some(prepared.context.clone());
        self.coordination = if prepared.enabled && !self.is_missing_workspace() {
            crate::local_coordination::register_with_context(
                &prepared.context,
                self.paths.data_dir.clone(),
                self.id.clone(),
                self.workspace.clone(),
            )
            .await
        } else {
            None
        };
    }

    /// The native launch root a child of this session must inherit.
    pub(crate) fn coordination_child_root(&self) -> Option<&std::ffi::OsStr> {
        self.coordination_context
            .as_ref()
            .and_then(|context| context.child_root())
    }

    /// Replace the incarnation after a committed transition.
    ///
    /// The opt-in decision is read again once. A disabled edit therefore closes
    /// the old row and publishes nothing, while the launch context is retained
    /// so a later re-enable never re-resolves the root. An unchanged session
    /// keeps its guard: this only runs from a committed resume, clear or switch.
    pub(super) async fn replace_coordination(&mut self) {
        if self.coordination_mode != crate::local_coordination::RegistrationMode::Automatic {
            return;
        }
        let Some(context) = self.coordination_context.clone() else {
            return;
        };
        if self.is_missing_workspace() {
            if let Some(mut previous) = self.coordination.take() {
                let _ = previous.close().await;
            }
            return;
        }
        let prepared = crate::local_coordination::prepare_next_incarnation(
            context,
            self.paths.data_dir.clone(),
        )
        .await;
        let previous = self.coordination.take();
        self.publish_coordination(&prepared).await;
        // Closed even when the new attempt is disabled or failed.
        if let Some(mut previous) = previous {
            let _ = previous.close().await;
        }
    }

    /// Follows EnterWorktree/ExitWorktree from the last turn: the bound
    /// worktree, or the recorded source folder once a worktree is left.
    pub fn sync_workspace(&mut self) -> Result<()> {
        if self.is_missing_workspace() {
            return Ok(());
        }
        let target = match deepseek_code_core::worktree::hooks::status(&self.store.db, &self.id)? {
            Some(state) => state["path"].as_str().map(std::path::PathBuf::from),
            // A worktree checkout has a .git file; the main checkout a directory.
            None if self.workspace.join(".git").is_file() => self.store.db.conversation_metadata(&self.id)?.and_then(|row|row.workspace_path.map(Into::into)),
            None => None,
        };
        if let Some(target) = target.filter(|path| path.is_dir() && *path != self.workspace) {
            std::env::set_current_dir(&target)?;
            self.workspace = target;
            if let Some(monitor) = self.engine.resource_monitor() {
                monitor.update_workspace(self.workspace.clone());
            }
            // Only an actual change asks the registry worker for a new
            // observation; the fenced write stays on that worker.
            if let Some(guard) = self.coordination.as_ref() {
                guard.request_workspace_refresh(self.workspace.clone());
            }
        }
        Ok(())
    }
}
