//! The durable state of one Checkpoint task and the rules that move it.
//!
//! The record lives in the Supervisor's session. It is written before every
//! Operator segment and after every check, so a restart or a compaction keeps
//! the original goal, the criteria, the latest evidence and the next step.
use super::evidence::Evidence;
use anyhow::{bail, ensure, Result};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

pub const START_TOOL: &str = "OperatorStart";
pub const CHECK_TOOL: &str = "OperatorCheck";
/// The agent type an Operator session is bound to.
pub const OPERATOR_AGENT: &str = "operator";
pub const OPERATOR_PROMPT: &str = include_str!("operator.md");
const SUPERVISOR_PROMPT: &str = include_str!("supervisor.md");
/// Checks in a row without progress that pause a task.
const STALL_LIMIT: u32 = 2;
const KEPT_CHECKS: usize = 30;

/// The Supervisor's tools: the full shell, reading and asking. File changes
/// are the Operator's work, so there are no editing tools.
pub const SUPERVISOR_TOOLS: [&str; 13] = [
    "AskUserQuestion",
    "Bash",
    "CompactContext",
    "ContextSearch",
    "Glob",
    "Grep",
    "Read",
    "TaskGet",
    "TaskStop",
    "WebFetch",
    "WebSearch",
    START_TOOL,
    CHECK_TOOL,
];

pub fn handles(tool: &str) -> bool {
    matches!(tool, START_TOOL | CHECK_TOOL)
}

/// The Supervisor's tools within the limits of an agent bound to the session.
pub fn supervisor_tools(agent: Option<&[String]>) -> Vec<String> {
    SUPERVISOR_TOOLS
        .iter()
        .filter(|name| {
            handles(name) || agent.is_none_or(|tools| tools.iter().any(|tool| tool == *name))
        })
        .map(|name| (*name).to_owned())
        .collect()
}

/// The Supervisor's own system prompt: the identity line and the user's
/// additional instructions stay, the coding guidance does not.
pub fn supervisor_prompt(base: &str) -> String {
    let instructions = SUPERVISOR_PROMPT.trim();
    let Some(blocks) = crate::prompt::cache_blocks(base) else {
        // The user replaced the built-in prompt.
        return format!("{}\n\n{instructions}", base.trim_end()).trim().to_owned();
    };
    let mut prompt = format!("{}\n\n{instructions}", blocks[0].0);
    for (text, _) in blocks.iter().filter(|(_, fixed)| !fixed) {
        prompt.push_str("\n\n");
        prompt.push_str(text);
    }
    prompt
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// The Operator is working, or was when the process stopped.
    Running,
    /// The Operator stopped and the Supervisor has not answered yet.
    AwaitingCheck,
    /// The Supervisor needs the user or something external.
    Blocked,
    /// Out of budget or stuck; only the user can let it go on.
    Paused,
    Passed,
}

impl TaskStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::AwaitingCheck => "awaiting check",
            Self::Blocked => "blocked",
            Self::Paused => "paused",
            Self::Passed => "passed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Continue,
    Correct,
    Blocked,
    Pass,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Criterion {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub met: bool,
    #[serde(default)]
    pub evidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub number: u32,
    pub at: String,
    /// Why the Operator stopped.
    pub reason: String,
    pub calls: u32,
    pub evidence: Evidence,
    #[serde(default)]
    pub verdict: Option<Verdict>,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub goal: String,
    #[serde(default)]
    pub constraints: Vec<String>,
    pub criteria: Vec<Criterion>,
    #[serde(default)]
    pub stage: String,
    pub status: TaskStatus,
    #[serde(default)]
    pub operator_session: Option<String>,
    /// HEAD when the task started; changes are reported against it.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// Paths that were already changed then.
    #[serde(default)]
    pub already_changed: Vec<String>,
    /// What the Operator was last told to do.
    pub next_step: String,
    pub calls_used: u32,
    /// The most model calls the task may use. `None` sets no limit.
    #[serde(default)]
    pub budget: Option<u32>,
    #[serde(default)]
    pub stalled: u32,
    /// The Supervisor turn that last moved the task. That turn can neither
    /// lift its own pause nor replace an open task to get around a check.
    #[serde(default)]
    pub turn: String,
    #[serde(default)]
    pub out_of_scope: Vec<String>,
    #[serde(default)]
    pub checks: Vec<Check>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartInput {
    pub goal: String,
    pub instructions: String,
    pub criteria: Vec<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub fresh_operator: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CriterionResult {
    pub id: String,
    pub met: bool,
    #[serde(default)]
    pub evidence: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckInput {
    pub verdict: Verdict,
    pub progress: bool,
    pub reason: String,
    #[serde(default)]
    pub stop: String,
    #[serde(default)]
    pub next: String,
    #[serde(default)]
    pub verify: String,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub criteria: Vec<CriterionResult>,
    #[serde(default)]
    pub checks: Vec<String>,
    #[serde(default)]
    pub out_of_scope: Vec<String>,
}

/// What the host does after a verdict.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Send this to the Operator.
    Run(String),
    /// Run these commands, then call `Task::accept`.
    Verify(Vec<String>),
    /// The task stopped; tell the user why.
    Stopped(String),
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn filled(text: &str, what: &str, limit: usize) -> Result<String> {
    let text = text.trim();
    ensure!(!text.is_empty(), "{what} is required");
    ensure!(text.len() <= limit, "{what} must be at most {limit} bytes");
    Ok(text.to_owned())
}

impl Task {
    pub fn new(input: &StartInput, budget: Option<u32>, turn: &str) -> Result<Self> {
        ensure!(
            (1..=20).contains(&input.criteria.len()),
            "Give 1 to 20 acceptance criteria"
        );
        ensure!(input.constraints.len() <= 20, "Give at most 20 constraints");
        let criteria = input
            .criteria
            .iter()
            .enumerate()
            .map(|(index, text)| {
                Ok(Criterion {
                    id: format!("C{}", index + 1),
                    text: filled(text, "Each criterion", 1000)?,
                    met: false,
                    evidence: String::new(),
                })
            })
            .collect::<Result<_>>()?;
        let constraints = input
            .constraints
            .iter()
            .map(|text| filled(text, "Each constraint", 1000))
            .collect::<Result<_>>()?;
        let at = now();
        Ok(Self {
            id: uuid::Uuid::new_v4().to_string(),
            goal: filled(&input.goal, "goal", 8000)?,
            constraints,
            criteria,
            stage: input.stage.trim().to_owned(),
            status: TaskStatus::Running,
            operator_session: None,
            base_commit: None,
            already_changed: Vec::new(),
            next_step: filled(&input.instructions, "instructions", 16_000)?,
            calls_used: 0,
            budget,
            stalled: 0,
            turn: turn.to_owned(),
            out_of_scope: Vec::new(),
            checks: Vec::new(),
            created_at: at.clone(),
            updated_at: at,
        })
    }

    pub fn active(&self) -> bool {
        self.status != TaskStatus::Passed
    }

    /// The goal and criteria lead every message, so an Operator whose context
    /// was compacted still knows why it is changing something.
    pub fn operator_message(&self) -> String {
        let mut text = format!("# Goal\n{}\n", self.goal);
        if !self.constraints.is_empty() {
            text.push_str("\n# Constraints\n");
            for constraint in &self.constraints {
                let _ = writeln!(text, "- {constraint}");
            }
        }
        text.push_str("\n# Acceptance criteria\n");
        for criterion in &self.criteria {
            let met = if criterion.met { " (met)" } else { "" };
            let _ = writeln!(text, "- {}: {}{met}", criterion.id, criterion.text);
        }
        if !self.stage.is_empty() {
            let _ = write!(text, "\n# Current stage\n{}\n", self.stage);
        }
        let _ = write!(text, "\n# Next step\n{}", self.next_step);
        text
    }

    /// How many model calls the next segment may use.
    pub fn segment_calls(&self, per_check: u32) -> u32 {
        let left = self.budget.map(|budget| budget.saturating_sub(self.calls_used));
        left.map_or(per_check, |left| per_check.min(left)).max(1)
    }

    /// The budget, once it is used up.
    fn spent(&self) -> Option<u32> {
        self.budget.filter(|budget| self.calls_used >= *budget)
    }

    /// `12`, or `12/50` with a budget.
    pub fn calls_label(&self) -> String {
        match self.budget {
            Some(budget) => format!("{}/{budget}", self.calls_used),
            None => self.calls_used.to_string(),
        }
    }

    pub fn record_segment(&mut self, reason: &str, calls: u32, evidence: Evidence) {
        self.calls_used = self.calls_used.saturating_add(calls);
        // Only the latest check needs its command output.
        if let Some(check) = self.checks.last_mut() {
            check.evidence.shorten();
        }
        let number = self.checks.last().map_or(0, |check| check.number) + 1;
        self.checks.push(Check {
            number,
            at: now(),
            reason: reason.to_owned(),
            calls,
            evidence,
            verdict: None,
            note: String::new(),
        });
        if self.checks.len() > KEPT_CHECKS {
            self.checks.remove(0);
        }
        self.status = TaskStatus::AwaitingCheck;
        self.updated_at = now();
    }

    /// Whether this Supervisor turn may start another task over this one.
    pub fn ensure_replaceable(&self, turn: &str, answered: bool) -> Result<()> {
        ensure!(
            !self.active() || answered || self.turn != turn,
            "A task is already open in this turn ({}). Use {CHECK_TOOL} to go on with it",
            self.status.label()
        );
        Ok(())
    }

    /// Applies a verdict. `turn` identifies the Supervisor turn and `answered`
    /// tells whether the user answered a question in it after a pause.
    pub fn check(&mut self, input: &CheckInput, turn: &str, answered: bool) -> Result<Outcome> {
        ensure!(
            self.active(),
            "The last task has passed; use {START_TOOL} for new work"
        );
        let reason = filled(&input.reason, "reason", 4000)?;
        ensure!(input.checks.len() <= 10, "Give at most 10 checks");
        if self.status == TaskStatus::Paused {
            ensure!(
                answered || self.turn != turn,
                "The task is paused until the user replies. Tell the user where it is stuck and what you need"
            );
            if matches!(input.verdict, Verdict::Continue | Verdict::Correct) {
                self.stalled = 0;
                if let Some(budget) = self.spent() {
                    self.budget = Some(budget.saturating_add(self.calls_used));
                }
            }
        }
        for result in &input.criteria {
            let Some(criterion) = self.criteria.iter_mut().find(|c| c.id == result.id) else {
                let ids: Vec<_> = self.criteria.iter().map(|c| c.id.as_str()).collect();
                bail!("Unknown criterion {}. Use {}", result.id, ids.join(", "));
            };
            ensure!(
                !result.met || !result.evidence.trim().is_empty(),
                "Give the evidence that criterion {} is met",
                result.id
            );
            criterion.met = result.met;
            criterion.evidence = result.evidence.trim().to_owned();
        }
        for problem in &input.out_of_scope {
            let problem = problem.trim().to_owned();
            if !problem.is_empty() && !self.out_of_scope.contains(&problem) {
                self.out_of_scope.push(problem);
            }
        }
        let step = match input.verdict {
            Verdict::Correct => Some(self.correction(input)?),
            // Nothing drifted, so only a named next step replaces the last one.
            Verdict::Continue => Some(match input.next.trim() {
                "" => "You are on track. Carry on with the current step, then the rest of the goal.".to_owned(),
                next => format!("You are on track. {next}"),
            }),
            Verdict::Pass => {
                let open: Vec<_> = self.criteria.iter().filter(|c| !c.met).map(|c| c.id.as_str()).collect();
                ensure!(
                    open.is_empty(),
                    "Not accepted: {} not shown to be met. List every criterion with its evidence, or send the task back",
                    open.join(", ")
                );
                None
            }
            Verdict::Blocked => None,
        };
        if let Some(check) = self.checks.last_mut().filter(|check| check.verdict.is_none()) {
            check.verdict = Some(input.verdict);
            check.note = reason.clone();
        }
        if !input.stage.trim().is_empty() {
            self.stage = input.stage.trim().to_owned();
        }
        self.turn = turn.to_owned();
        self.updated_at = now();
        match input.verdict {
            Verdict::Pass => return Ok(Outcome::Verify(input.checks.clone())),
            Verdict::Blocked => {
                self.status = TaskStatus::Blocked;
                return Ok(Outcome::Stopped(format!(
                    "Recorded as blocked: {reason}. Tell the user what is missing. Call {CHECK_TOOL} again once it is resolved."
                )));
            }
            Verdict::Continue | Verdict::Correct => {}
        }
        self.next_step = step.unwrap_or_default();
        self.stalled = if input.progress { 0 } else { self.stalled + 1 };
        if self.stalled >= STALL_LIMIT {
            return Ok(self.pause(&format!("{STALL_LIMIT} checks in a row made no progress")));
        }
        if let Some(budget) = self.spent() {
            let used = format!("the budget of {budget} Operator model calls is used up");
            return Ok(self.pause(&used));
        }
        self.status = TaskStatus::Running;
        Ok(Outcome::Run(self.operator_message()))
    }

    fn correction(&self, input: &CheckInput) -> Result<String> {
        let next = filled(&input.next, "next", 16_000)?;
        let verify = filled(&input.verify, "verify", 4000)?;
        let stop = match input.stop.trim() {
            "" => String::new(),
            stop => format!("Stop: {stop}\n"),
        };
        Ok(format!(
            "The Supervisor checked your work and is correcting the course.\nWhy: {}\n{stop}Do next: {next}\nVerify: {verify}",
            input.reason.trim()
        ))
    }

    fn pause(&mut self, why: &str) -> Outcome {
        self.status = TaskStatus::Paused;
        Outcome::Stopped(format!(
            "Paused: {why}. The Operator was not started. Tell the user where the task is stuck, what was tried and what you suggest, then wait for the reply."
        ))
    }

    /// The host ran the Supervisor's checks and all of them succeeded.
    pub fn accept(&mut self) {
        self.status = TaskStatus::Passed;
        self.updated_at = now();
    }

    /// The host's checks failed, so the task is not accepted.
    pub fn reject(&mut self) {
        self.status = TaskStatus::AwaitingCheck;
        if let Some(check) = self.checks.last_mut() {
            check.verdict = None;
        }
        self.updated_at = now();
    }

    /// The state the Supervisor needs to judge the last segment.
    pub fn report(&self) -> String {
        let mut text = String::new();
        if let Some(check) = self.checks.last() {
            let _ = writeln!(
                text,
                "Check {}: {} ({} model calls, {} used in total)",
                check.number, check.reason, check.calls, self.calls_label()
            );
            text.push_str(&check.evidence.render());
        }
        let _ = write!(text, "\nGoal: {}\n", self.goal);
        for constraint in &self.constraints {
            let _ = writeln!(text, "Constraint: {constraint}");
        }
        if !self.stage.is_empty() {
            let _ = writeln!(text, "Stage: {}", self.stage);
        }
        text.push_str("Criteria:\n");
        for criterion in &self.criteria {
            let mark = if criterion.met { "met" } else { "open" };
            let _ = write!(text, "- {} [{mark}] {}", criterion.id, criterion.text);
            if !criterion.evidence.is_empty() {
                let _ = write!(text, " ({})", criterion.evidence);
            }
            text.push('\n');
        }
        if self.stalled > 0 {
            let _ = writeln!(
                text,
                "The last check found no progress. One more pauses the task."
            );
        }
        text
    }

    /// Sent at the start of a Supervisor turn while a task is open.
    pub fn reminder(&self) -> Option<String> {
        let state = match self.status {
            TaskStatus::Passed => return None,
            TaskStatus::Running => "The Operator was interrupted before its check. Its session and changes are kept.",
            TaskStatus::AwaitingCheck => "The Operator is waiting for your check.",
            TaskStatus::Blocked => "The task is blocked.",
            TaskStatus::Paused => "The task is paused until the user decides.",
        };
        Some(format!(
            "<system-reminder>\nA Checkpoint task is open. {state} Use {CHECK_TOOL} to go on with it, or {START_TOOL} if the user wants something else.\n\n{}\nLast instruction to the Operator: {}\n</system-reminder>",
            self.report().trim(),
            self.next_step
        ))
    }
}

/// The status an Operator's final report claims.
pub fn reported_status(text: &str) -> Option<&'static str> {
    text.lines().rev().find_map(|line| {
        let line = line.trim().trim_matches(|c| matches!(c, '*' | '`' | '#' | ' '));
        let status = line.strip_prefix("STATUS:")?.trim().to_ascii_lowercase();
        ["done", "milestone", "blocked"]
            .into_iter()
            .find(|known| status.starts_with(known))
    })
}

#[cfg(test)]
#[path = "task_tests.rs"]
mod tests;
