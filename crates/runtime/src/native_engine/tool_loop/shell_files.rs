//! Drive the shell and its file requests on the same turn. Only the shell
//! future sees the sender; a nested tool never inherits the Bash approval.
use super::observed_files::with_field;
use super::*;
use crate::tools::shell_files::{Request, HOST};

impl ToolLoopExecutor {
    pub(super) fn can_bridge_files(&self, name: &str, input: &Value) -> bool {
        is_foreground_bash_call(name, input)
            && self.remote.is_none()
            && !self.read_only_shell
            && !self.skill_shell_active
            && self.permission_manager.is_some()
            && input["interaction"] != "pty"
            && input["command"].as_str().is_some_and(|command| {
                [
                    "dc-read",
                    "dc-lsp",
                    "dc-edit",
                    "dc-write",
                    "apply_patch",
                    "dc-apply-patch",
                ]
                .iter()
                .any(|name| command.contains(name))
            })
    }

    // Mode and tool-loading switches normally decide what schemas a model
    // sees. The built-in Bash-only mode intentionally exposes these actions
    // through Bash instead. Never override an agent or explicit user restriction.
    fn check_shell_file_tool(&self, name: &str) -> Result<()> {
        anyhow::ensure!(
            self.tool_is_allowed(name),
            "{name} is not allowed for this agent"
        );
        let root = self
            .search_config_path
            .as_deref()
            .and_then(crate::data_layout::data_root_of);
        let settings = root
            .map(crate::services::customization::load)
            .transpose()?
            .unwrap_or_default();
        let mode = self.mode_override.clone().or_else(|| {
            root.map(|root| {
                crate::modes::active_mode_for_workspace(
                    root,
                    Some(std::path::Path::new(&self.workspace_cwd)),
                )
            })
        });
        let project = mode
            .as_ref()
            .map(|mode| mode.project.clone())
            .unwrap_or_default();
        let settings = settings.with_project_tools(&project);
        if let Some(mode) = mode {
            let selected = settings.clone().with_mode(&mode);
            if mode.id != "bash" || !mode.offers_tool("Bash") {
                anyhow::ensure!(
                    selected
                        .mode_tools
                        .as_ref()
                        .is_none_or(|tools| tools.contains(name)),
                    "{name} is disabled in this mode"
                );
            }
        }
        anyhow::ensure!(
            settings.project_tools.get(name) != Some(&false),
            "{name} is disabled in this project"
        );
        for tool in [name, "FileEdit"] {
            if tool == "FileEdit" && matches!(name, "Read" | "LSP") {
                continue;
            }
            anyhow::ensure!(
                !settings.is_disabled(tool)
                    && !settings
                        .tool_loading
                        .get(tool)
                        .is_some_and(|s| !s.enabled && !s.on_demand),
                "{tool} is disabled"
            );
        }
        anyhow::ensure!(
            settings.custom_tool(name).is_none(),
            "file commands require the built-in {name} tool"
        );
        Ok(())
    }

    async fn serve_file_request(
        &mut self,
        request: Request,
        receipts: &mut Vec<Value>,
    ) -> Result<String> {
        let (name, input) = request.parse()?;
        self.check_shell_file_tool(name)?;
        let id = self.next_invocation_id();
        // The loading exception is restricted to the validated built-in name.
        // Native dispatch still checks hooks, plan/sandbox policy, explicit
        // denies, confirmation, read versions and per-path patch permissions.
        let previous = self.host_tool.replace(name.into());
        let prepared = Box::pin(self.prepare_tool_call(name, &input, &id)).await;
        self.host_tool = previous;
        let ran = match prepared.step {
            CallStep::Finished(result) => result,
            CallStep::Builtin(actual, approved) => {
                // Hooks and approval edits must not inject private launch options.
                if name == "LSP" {
                    crate::tools::validate_lsp_input(&actual)?;
                }
                let cwd = self.get_workspace_cwd().to_owned();
                let result = Box::pin(self.run_builtin(name, &actual, &id, &cwd, approved)).await;
                if !matches!(name, "Read" | "LSP") {
                    if let Ok(value) = &result {
                        receipts.push(json!({"tool_name":name,"result":value}));
                    }
                }
                let (text, failed) = self.finish_builtin(name, &actual, &id, result);
                (actual, text, failed)
            }
        };
        let (_, output, failed) = self
            .complete_tool_call(name, &id, prepared.pre_contexts, ran)
            .await;
        if self.mcp_outputs.remove(&id).is_some() {
            anyhow::bail!("use the native Read tool for images");
        }
        if failed {
            anyhow::bail!("{output}");
        }
        Ok(output)
    }

    pub(super) async fn run_file_shell(
        &mut self,
        input: &Value,
        id: &str,
        cwd: &str,
        approved: bool,
    ) -> Result<Value> {
        let before = self.files_before("Bash", &[input]).await;
        let (tx, mut requests) = mpsc::channel(8);
        let (run, mut asker) = self
            .prepare_regular_builtin("Bash", input, Some(id), cwd, approved)
            .await;
        let root = self
            .search_config_path
            .as_deref()
            .and_then(crate::data_layout::data_root_of)
            .map(ToOwned::to_owned);
        let enabled = self.summary_enabled(root.as_deref());
        let run = Self::capture_command(
            root.as_deref(),
            enabled,
            id,
            Some(crate::tools::bash_spill::DISK_CAP),
            run,
        );
        let run = crate::tools::background_shell::FOREGROUND_CALL
            .scope(id.to_owned(), HOST.scope(Some(tx), run));
        tokio::pin!(run);
        let mut receipts = Vec::new();
        let _ = self
            .event_tx
            .send(EngineEvent::BashExecution {
                tool_use_id: id.into(),
                started_at_ms: Some(chrono::Utc::now().timestamp_millis()),
            })
            .await;
        let result = loop {
            tokio::select! {
                biased;
                result = &mut run => break result,
                Some((request, reply)) = requests.recv() => {
                    if !reply.is_closed() {
                        if !request.mentioned_by(input["command"].as_str().unwrap_or_default()) {
                            let _ = reply.send(Err(anyhow!("name the file command in the foreground Bash call")));
                            continue;
                        }
                        let answer = Box::pin(self.serve_file_request(request, &mut receipts)).await;
                        let _ = reply.send(answer);
                    }
                }
                Some((url, reply)) = async { asker.as_mut()?.1.recv().await } => {
                    let _ = reply.send(Box::pin(self.approve_sandbox_host(&url)).await);
                }
            }
        };
        let _ = self
            .event_tx
            .send(EngineEvent::BashExecution {
                tool_use_id: id.into(),
                started_at_ms: None,
            })
            .await;
        if receipts.is_empty() {
            return self.with_file_changes(before, result).await;
        }
        // These are host receipts, not parsed stdout. Keep successful writes
        // even if a later command failed, timed out or redirected all output.
        let result = with_field(result, "file_tool_results", Value::Array(receipts));
        self.with_file_changes(before, result).await
    }
}
