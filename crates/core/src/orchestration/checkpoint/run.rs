//! Runs the Operator for a Supervisor session. Compiled as a child of
//! `native_engine::tool_loop`, whose executor it extends.
use super::delegation::{ChildKind, OperatorLaunch};
use super::{ExecutorHistory, ToolLoopExecutor};
use crate::db::session_store::{settings, SessionDb};
use crate::orchestration::checkpoint::{
    config::{is_gpt, GPT_OPERATOR_REMINDER_TOKENS},
    evidence::{add_changes, baseline, CommandRun, Evidence, SegmentLog},
    task::{reported_status, CheckInput, Outcome, StartInput, OPERATOR_AGENT, START_TOOL},
    CheckpointConfig, Task,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

/// What a Supervisor session keeps for its Operator.
pub(in crate::native_engine) struct Supervisor {
    /// The coding prompt the session would have had without the role.
    pub base_prompt: String,
    pub file_editing_slot: Option<crate::prompt::file_editing::Slot>,
    pub tools: Option<Vec<String>>,
    pub read_only_shell: bool,
    /// The user answered a question in this turn since the last stop.
    pub answered: bool,
}

/// The limits of the Operator segment an executor is running.
pub(in crate::native_engine) struct OperatorRun {
    pub calls: usize,
    pub reminder_tokens: Option<u64>,
    pub log: Arc<SegmentLog>,
}

/// Saves the segment even when the turn is cancelled while the Operator runs.
struct Segment {
    shard: SessionDb,
    task: Task,
    log: Arc<SegmentLog>,
    finished: bool,
}

impl Segment {
    fn save(&self) -> Result<()> {
        save(&self.shard, &self.task)
    }

    fn finish(mut self, reason: &str, evidence: Evidence) -> Result<Task> {
        self.task.record_segment(reason, self.log.calls(), evidence);
        self.finished = true;
        self.save()?;
        Ok(self.task.clone())
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let evidence = self.log.evidence("");
        self.task.record_segment(
            "the Operator was interrupted",
            self.log.calls(),
            evidence,
        );
        if let Err(error) = self.save() {
            tracing::warn!(%error, "Could not save the interrupted Checkpoint segment");
        }
    }
}

fn save(shard: &SessionDb, task: &Task) -> Result<()> {
    shard
        .write(|w| w.set_setting(settings::CHECKPOINT_TASK, task))
        .context("Saving the Checkpoint task")
}

impl ToolLoopExecutor {
    /// The token count at which this Operator is asked to compact, when that
    /// comes before automatic compaction.
    pub(super) fn operator_reminder_tokens(
        &self,
        prefs: &settings::Preferences,
        window: u64,
    ) -> Option<u64> {
        let tokens = self.operator.as_ref()?.reminder_tokens?;
        (tokens < prefs.autocompact_tokens(window).unwrap_or(window)).then_some(tokens)
    }

    pub(super) fn operator_segment_over(&self, iteration: usize) -> bool {
        self.operator
            .as_ref()
            .is_some_and(|operator| iteration + 1 >= operator.calls)
    }

    /// Counts model calls, not tool calls. A network retry stays in its call.
    pub(super) fn note_operator_call(&self, iteration: usize) {
        if let Some(operator) = &self.operator {
            operator.log.model_call(iteration + 1);
        }
    }

    pub(super) async fn execute_checkpoint_tool(
        &mut self,
        name: &str,
        input: &Value,
        tool_use_id: &str,
    ) -> (String, bool) {
        let result = if name == START_TOOL {
            Box::pin(self.start_operator(input, tool_use_id)).await
        } else {
            Box::pin(self.check_operator(input, tool_use_id)).await
        };
        match result {
            Ok(text) => (text, false),
            Err(error) => (format!("Error: {error:#}"), true),
        }
    }

    fn checkpoint_storage(&self) -> Result<(SessionDb, CheckpointConfig, bool)> {
        let supervisor = self
            .supervisor
            .as_ref()
            .context("Only a Checkpoint Supervisor can use this tool. Choose Checkpoint in /orchestration")?;
        let Some(ExecutorHistory::Session(shard)) = &self.executor_history else {
            anyhow::bail!("Checkpoint needs a saved session");
        };
        let root = self
            .search_config_path
            .as_deref()
            .and_then(crate::data_layout::data_root_of)
            .context("Runtime directory is unavailable")?;
        Ok((shard.clone(), CheckpointConfig::load(root)?, supervisor.answered))
    }

    async fn start_operator(&mut self, input: &Value, tool_use_id: &str) -> Result<String> {
        let (shard, config, answered) = self.checkpoint_storage()?;
        let input: StartInput =
            serde_json::from_value(input.clone()).context("Invalid OperatorStart input")?;
        let previous = shard.read(|r| r.setting(settings::CHECKPOINT_TASK))?;
        let mut task = Task::new(&input, config.max_calls, &self.turn_scope)?;
        if let Some(previous) = previous {
            previous.ensure_replaceable(&self.turn_scope, answered)?;
            if !input.fresh_operator {
                task.operator_session = previous.operator_session;
            }
        }
        (task.base_commit, task.already_changed) = baseline(&self.checkpoint_workspace()).await;
        self.run_operator(shard, task, &config, tool_use_id).await
    }

    async fn check_operator(&mut self, input: &Value, tool_use_id: &str) -> Result<String> {
        let (shard, config, answered) = self.checkpoint_storage()?;
        let input: CheckInput =
            serde_json::from_value(input.clone()).context("Invalid OperatorCheck input")?;
        let mut task = shard
            .read(|r| r.setting(settings::CHECKPOINT_TASK))?
            .context("No Checkpoint task is open. Use OperatorStart")?;
        let outcome = task.check(&input, &self.turn_scope, answered)?;
        match outcome {
            Outcome::Run(_) => self.run_operator(shard, task, &config, tool_use_id).await,
            Outcome::Stopped(text) => {
                save(&shard, &task)?;
                self.forget_answer();
                Ok(text)
            }
            Outcome::Verify(commands) => {
                let runs = self.run_acceptance(&commands, tool_use_id).await;
                let passed = runs.iter().all(CommandRun::passed);
                let mut text = if passed {
                    task.accept();
                    "Accepted. Report the result to the user.".to_owned()
                } else {
                    task.reject();
                    "Not accepted: a check did not exit with 0. Send the task back with `correct`, or `blocked` if only the user can resolve it.".to_owned()
                };
                save(&shard, &task)?;
                for run in &runs {
                    text.push_str("\n\n");
                    text.push_str(&run.render());
                }
                if passed && !task.out_of_scope.is_empty() {
                    text.push_str("\n\nFound outside the task:\n- ");
                    text.push_str(&task.out_of_scope.join("\n- "));
                }
                ensure!(passed, "{text}");
                Ok(text)
            }
        }
    }

    fn forget_answer(&mut self) {
        if let Some(supervisor) = &mut self.supervisor {
            supervisor.answered = false;
        }
    }

    fn checkpoint_workspace(&self) -> PathBuf {
        PathBuf::from(&self.workspace_cwd)
    }

    /// Runs the Supervisor's acceptance commands through the normal Bash path:
    /// hooks, permission rules and the sandbox apply. Only the read-only limit
    /// of an agent bound to the session is lifted.
    async fn run_acceptance(&mut self, commands: &[String], id: &str) -> Vec<CommandRun> {
        let mut runs = Vec::with_capacity(commands.len());
        for (index, command) in commands.iter().enumerate() {
            let input = json!({"command":command,"description":"Acceptance check","timeout":600_000});
            let read_only = std::mem::replace(&mut self.read_only_shell, false);
            let id = format!("{id}-check-{}", index + 1);
            let (_, output, failed) =
                Box::pin(self.execute_tool_call("Bash", &input, &id)).await;
            self.read_only_shell = read_only;
            let run = CommandRun::new(command, &output, failed);
            let passed = run.passed();
            runs.push(run);
            if !passed {
                break;
            }
        }
        runs
    }

    async fn operator_launch(
        &self,
        task: &Task,
        config: &CheckpointConfig,
        log: Arc<SegmentLog>,
    ) -> Result<OperatorLaunch> {
        let supervisor = self.supervisor.as_ref().context("Supervisor unavailable")?;
        let Some(ExecutorHistory::Session(shard)) = &self.executor_history else {
            anyhow::bail!("Checkpoint needs a saved session");
        };
        let operator =
            config.operator_model(shard.read(|r| r.setting(settings::CHECKPOINT_SESSION_MODEL))?);
        let mut provider = match operator.selector() {
            Some((provider, model)) => self
                .provider_manager
                .as_ref()
                .context("Provider settings are unavailable")?
                .lock()
                .await
                .resolve_selected(provider, model)
                .with_context(|| {
                    format!("The Operator model {provider}::{model} is not available. Choose another in /orchestration")
                })?,
            None => self.provider.clone(),
        };
        if let Some(effort) = &operator.effort {
            provider.model.effort = Some(effort.clone());
        }
        let parent = self.conv_id.as_deref().context("Session unavailable")?;
        let session = match &task.operator_session {
            // A forked session must not drive the original's Operator.
            Some(id) => self.owns_child(parent, id)?.then(|| id.clone()),
            None => None,
        };
        Ok(OperatorLaunch {
            session,
            provider,
            base_prompt: supervisor.base_prompt.clone(),
            file_editing_slot: supervisor.file_editing_slot,
            tools: supervisor.tools.clone(),
            read_only_shell: supervisor.read_only_shell,
            run: OperatorRun {
                calls: task.segment_calls(config.calls_per_check) as usize,
                reminder_tokens: is_gpt(&self.provider.model.id)
                    .then_some(GPT_OPERATOR_REMINDER_TOKENS),
                log,
            },
        })
    }

    async fn run_operator(
        &mut self,
        shard: SessionDb,
        task: Task,
        config: &CheckpointConfig,
        tool_use_id: &str,
    ) -> Result<String> {
        if let Some(manager) = &self.permission_manager {
            ensure!(
                manager.get_mode() != crate::permissions::PermissionMode::PlanMode,
                "The session is in plan mode, so the Operator cannot change anything. Present the plan to the user and ask them to leave plan mode"
            );
        }
        let log = Arc::new(SegmentLog::for_call(tool_use_id));
        let launch = self.operator_launch(&task, config, log.clone()).await?;
        let calls = launch.run.calls;
        let previous = task
            .checks
            .iter()
            .rev()
            .find_map(|check| check.evidence.fingerprint.clone());
        let description = format!("Operator: {}", task.goal.lines().next().unwrap_or_default());
        let input = json!({
            "prompt": task.operator_message(),
            "agent_type": OPERATOR_AGENT,
            "description": description.chars().take(80).collect::<String>(),
        });
        let prepared =
            Box::pin(self.prepare_child(&input, None, None, None, ChildKind::Operator(launch)))
                .await?;
        let mut segment = Segment {
            shard,
            task,
            log: log.clone(),
            finished: false,
        };
        segment.task.operator_session = Some(prepared.id().to_owned());
        segment.save()?;
        self.forget_answer();
        let result = Box::pin(self.run_prepared(prepared, &input, tool_use_id)).await;
        let (reason, report) = match result {
            Ok(value) => {
                let report = value["result"].as_str().unwrap_or_default().to_owned();
                let reason = if log.stop_reason().as_deref() == Some("checkpoint") {
                    format!("{calls} model calls since the last check")
                } else {
                    match reported_status(&report) {
                        Some("done") => "the Operator says it is done; not accepted yet".into(),
                        Some("milestone") => "the Operator reached a milestone".into(),
                        Some("blocked") => "the Operator is blocked".into(),
                        _ => "the Operator ended its turn".to_owned(),
                    }
                };
                (reason, report)
            }
            Err(error) => {
                self.adopt_child_interruption(&error);
                (format!("the Operator stopped with an error: {error:#}"), String::new())
            }
        };
        let mut evidence = log.evidence(&report);
        add_changes(
            &mut evidence,
            &self.checkpoint_workspace(),
            segment.task.base_commit.as_deref(),
            &segment.task.already_changed,
            previous.as_deref(),
        )
        .await;
        Ok(segment.finish(&reason, evidence)?.report())
    }
}
