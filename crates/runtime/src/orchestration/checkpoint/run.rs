//! Switches a Checkpoint session between its two models. Compiled as a child
//! of `native_engine::tool_loop`, whose executor it extends.
use super::super::provider_manager::ResolvedProvider;
use super::{EngineEvent, ExecutorHistory, ToolLoopExecutor};
use crate::db::session_store::{settings, SessionDb};
use crate::orchestration::checkpoint::{
    evidence::{baseline, changes, CommandRun, Evidence},
    task::{reported_status, CheckInput, Outcome, StartInput, START_TOOL},
    CheckpointConfig, Task,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;

pub(super) const OPERATOR: &str = "operator";

/// What a Checkpoint session keeps during a turn. Every turn starts with the
/// Supervisor.
#[derive(Default)]
pub(in crate::native_engine) struct Checkpoint {
    /// The user answered a question in this turn since the last stop.
    pub answered: bool,
    operator: Option<Operator>,
    /// The Supervisor's side while the Operator has the session.
    supervisor: Option<Side>,
    /// The messages that named the roles were compacted away.
    pub(in crate::native_engine) compacted: bool,
    /// Whether the interface was last told that the Operator is at work.
    shown: Option<bool>,
}

/// What differs between the models; everything else is shared.
#[derive(Clone)]
struct Side {
    provider: ResolvedProvider,
    selector: String,
    output_limit: u32,
}

/// The Operator's stretch of model calls up to the next check.
struct Operator {
    segment: Segment,
    side: Side,
    /// `None` when there are no checks along the way and no budget.
    limit: Option<u32>,
    /// The loop step last counted. `None` until the Operator's first call, so
    /// the rest of the batch that started it still belongs to the Supervisor.
    step: Option<usize>,
}

/// Saves the stretch even when the turn is cancelled during it.
struct Segment {
    shard: SessionDb,
    task: Task,
    calls: u32,
    finished: bool,
}

impl Segment {
    fn finish(mut self, reason: &str, evidence: Evidence) -> Result<Task> {
        self.finished = true;
        self.task.record_segment(reason, self.calls, evidence);
        save(&self.shard, &self.task)?;
        Ok(self.task.clone())
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.task.record_segment(
            "the Operator was interrupted",
            self.calls,
            Evidence::default(),
        );
        if let Err(error) = save(&self.shard, &self.task) {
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
    /// Puts the model whose turn it is in place before a model call.
    pub(super) async fn begin_checkpoint_step(&mut self, iteration: usize) {
        let Some(checkpoint) = &mut self.checkpoint else {
            return;
        };
        let next = match &mut checkpoint.operator {
            Some(operator) => {
                // A change of wire protocol enters the same step again.
                if operator.step != Some(iteration) {
                    operator.step = Some(iteration);
                    operator.segment.calls += 1;
                }
                let side = operator.side.clone();
                checkpoint.supervisor.get_or_insert_with(|| Side {
                    provider: self.provider.clone(),
                    selector: self.model_selector.clone(),
                    output_limit: self.output_limit,
                });
                Some(side)
            }
            None => checkpoint.supervisor.take(),
        };
        let operating = checkpoint.operator.is_some();
        let announce = checkpoint.shown != Some(operating);
        checkpoint.shown = Some(operating);
        if let Some(side) = next {
            self.provider = side.provider;
            self.model_selector = side.selector;
            self.output_limit = side.output_limit;
            self.max_tokens = side.output_limit;
        }
        if announce {
            let event = EngineEvent::CheckpointRole {
                operator: operating,
            };
            let _ = self.event_tx.send(event).await;
        }
    }

    /// The Operator's effort and window survive a refreshed provider.
    pub(super) fn keep_operator_limits(&self, provider: &mut ResolvedProvider) {
        if let Some(operator) = self.active_operator() {
            provider.model.effort = operator.side.provider.model.effort.clone();
            provider.model.context_window = operator.side.provider.model.context_window;
        }
    }

    fn active_operator(&self) -> Option<&Operator> {
        let operator = self.checkpoint.as_ref()?.operator.as_ref()?;
        operator.step.is_some().then_some(operator)
    }

    /// Repeats the task and whose turn it is after a compaction.
    pub(super) fn role_after_compaction(&mut self) -> Result<Option<String>> {
        let Some(checkpoint) = &mut self.checkpoint else {
            return Ok(None);
        };
        if !std::mem::take(&mut checkpoint.compacted) {
            return Ok(None);
        }
        if let Some(operator) = &checkpoint.operator {
            let task = operator.segment.task.assignment();
            return Ok(Some(format!(
                "<system-reminder>\n{task}\n</system-reminder>"
            )));
        }
        let Some(ExecutorHistory::Session(shard)) = &self.executor_history else {
            return Ok(None);
        };
        let task = shard.read(|r| r.setting(settings::CHECKPOINT_TASK))?;
        Ok(task.and_then(|task| task.reminder()))
    }

    /// The role sent and saved with a request.
    pub(super) fn mark_operator_request(&self, snapshot: &mut Value) {
        let Some(operator) = self.active_operator() else {
            return;
        };
        snapshot["role"] = OPERATOR.into();
        let Some(id) = snapshot["id"].as_str() else {
            return;
        };
        let saved = operator.segment.shard.write(|w| {
            let mut ids = w.setting(settings::OPERATOR_REQUESTS)?.unwrap_or_default();
            ids.push(id.to_owned());
            w.set_setting(settings::OPERATOR_REQUESTS, &ids)
        });
        if let Err(error) = saved {
            tracing::warn!(%error, "Could not record an Operator request");
        }
    }

    /// Returns the message that gives the session back to the Supervisor, once
    /// the stretch is used up or the Operator stopped with `report`.
    pub(super) async fn operator_handover(
        &mut self,
        report: Option<&str>,
    ) -> Result<Option<String>> {
        let due =
            |operator: &Operator| report.is_some() || operator.limit.is_some_and(|limit| operator.segment.calls >= limit);
        if !self.active_operator().is_some_and(due) {
            return Ok(None);
        }
        let workspace = self.checkpoint_workspace();
        let operator = self.checkpoint.as_mut().and_then(|it| it.operator.take());
        let segment = operator.context("No Operator is at work")?.segment;
        let reason = match report.map(reported_status) {
            None => format!("{} model calls since the last check", segment.calls),
            Some(Some("done")) => "the Operator says it is done; not accepted yet".into(),
            Some(Some("blocked")) => "the Operator is blocked".into(),
            Some(_) => "the Operator stopped".into(),
        };
        let previous = segment
            .task
            .checks
            .iter()
            .rev()
            .find_map(|check| check.evidence.fingerprint.clone());
        let evidence = changes(
            &workspace,
            segment.task.base_commit.as_deref(),
            &segment.task.already_changed,
            previous.as_deref(),
        )
        .await;
        Ok(Some(segment.finish(&reason, evidence)?.handover()))
    }

    pub(super) async fn execute_checkpoint_tool(
        &mut self,
        name: &str,
        input: &Value,
        tool_use_id: &str,
    ) -> (String, bool) {
        let result = if name == START_TOOL {
            Box::pin(self.start_operator(input)).await
        } else {
            Box::pin(self.check_operator(input, tool_use_id)).await
        };
        match result {
            Ok(text) => (text, false),
            Err(error) => (format!("Error: {error:#}"), true),
        }
    }

    fn checkpoint_storage(&self) -> Result<(SessionDb, CheckpointConfig, bool)> {
        let checkpoint = self.checkpoint.as_ref().context(
            "Only a Checkpoint session can use this tool. Choose Checkpoint in /orchestration",
        )?;
        ensure!(
            checkpoint.operator.is_none(),
            "Only the Supervisor can use this tool. As the Operator, do the work, or stop calling tools and report"
        );
        let Some(ExecutorHistory::Session(shard)) = &self.executor_history else {
            anyhow::bail!("Checkpoint needs a saved session");
        };
        let root = self
            .search_config_path
            .as_deref()
            .and_then(crate::data_layout::data_root_of)
            .context("Runtime directory is unavailable")?;
        Ok((
            shard.clone(),
            CheckpointConfig::load(root)?,
            checkpoint.answered,
        ))
    }

    async fn start_operator(&mut self, input: &Value) -> Result<String> {
        let (shard, config, answered) = self.checkpoint_storage()?;
        let input: StartInput =
            serde_json::from_value(input.clone()).context("Invalid OperatorStart input")?;
        let previous = shard.read(|r| r.setting(settings::CHECKPOINT_TASK))?;
        let mut task = Task::new(&input, config.max_calls, &self.turn_scope)?;
        if let Some(previous) = previous {
            previous.ensure_replaceable(&self.turn_scope, answered)?;
        }
        (task.base_commit, task.already_changed) = baseline(&self.checkpoint_workspace()).await;
        let assignment = task.assignment();
        self.hand_to_operator(shard, task, &config).await?;
        Ok(assignment)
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
            Outcome::Run(step) => {
                self.hand_to_operator(shard, task, &config).await?;
                Ok(step)
            }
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
        if let Some(checkpoint) = &mut self.checkpoint {
            checkpoint.answered = false;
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
            let input =
                json!({"command":command,"description":"Acceptance check","timeout":600_000});
            let read_only = std::mem::replace(&mut self.read_only_shell, false);
            let id = format!("{id}-check-{}", index + 1);
            let (_, output, failed) = Box::pin(self.execute_tool_call("Bash", &input, &id)).await;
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

    async fn operator_side(&self, shard: &SessionDb, config: &CheckpointConfig) -> Result<Side> {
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
        // The history must fit both models, so it is compacted for the smaller.
        provider.model.context_window = [
            provider.model.context_window,
            self.provider.model.context_window,
        ]
        .into_iter()
        .flatten()
        .min();
        ensure!(
            !crate::services::compaction::native::has_foreign_window(&self.messages, &provider),
            "The Operator's model cannot read this session's compacted history. Ask the user to run /compact first"
        );
        Ok(Side {
            selector: provider.model.id.clone(),
            output_limit: provider
                .model
                .max_tokens
                .filter(|&cap| cap > 0)
                .unwrap_or(8192),
            provider,
        })
    }

    async fn hand_to_operator(
        &mut self,
        shard: SessionDb,
        task: Task,
        config: &CheckpointConfig,
    ) -> Result<()> {
        if let Some(manager) = &self.permission_manager {
            ensure!(
                manager.get_mode() != crate::permissions::PermissionMode::PlanMode,
                "The session is in plan mode, so the Operator cannot change anything. Present the plan to the user and ask them to leave plan mode"
            );
        }
        let side = self.operator_side(&shard, config).await?;
        save(&shard, &task)?;
        let checkpoint = self.checkpoint.as_mut().context("Checkpoint is off")?;
        checkpoint.answered = false;
        checkpoint.operator = Some(Operator {
            limit: task.segment_calls(config.calls_per_check),
            side,
            step: None,
            segment: Segment {
                shard,
                task,
                calls: 0,
                finished: false,
            },
        });
        Ok(())
    }
}
