//! What the host saw during one Operator segment. The Supervisor judges this,
//! not only the Operator's own report.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::fmt::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Duration;

const REPORT_CHARS: usize = 4000;
const CHANGES_CHARS: usize = 4000;
const COMMANDS: usize = 20;
const COMMAND_CHARS: usize = 300;
const OUTPUT_CHARS: usize = 600;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRun {
    pub command: String,
    pub exit_code: Option<i64>,
    pub failed: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    /// The end of the Operator's own text.
    pub report: String,
    pub commands: Vec<CommandRun>,
    /// Commands left out of `commands`.
    #[serde(default)]
    pub earlier_commands: usize,
    /// Files the Operator's edit tools wrote.
    #[serde(default)]
    pub edited: Vec<String>,
    /// `git` summary against the commit the task started from.
    #[serde(default)]
    pub changes: String,
    /// Identifies the state of the files, to tell whether a segment moved it.
    #[serde(default)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub unchanged: bool,
}

pub(crate) fn tail(text: &str, limit: usize) -> String {
    let text = text.trim();
    let count = text.chars().count();
    if count <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().skip(count - limit).collect();
    format!("[…] {kept}")
}

fn head(text: &str, limit: usize) -> String {
    let mut kept: String = text.trim().chars().take(limit).collect();
    if text.trim().chars().count() > limit {
        kept.push_str(" […]");
    }
    kept
}

impl CommandRun {
    pub(crate) fn new(command: &str, output: &str, is_error: bool) -> Self {
        // A failed tool result is the same JSON after an "Error: " label.
        let json = output.strip_prefix("Error: ").unwrap_or(output);
        let value = serde_json::from_str::<Value>(json).unwrap_or(Value::Null);
        let exit_code = value["exit_code"].as_i64();
        let text = match (value["stdout"].as_str(), value["stderr"].as_str()) {
            (None, None) => output.to_owned(),
            (out, err) => [out, err]
                .into_iter()
                .flatten()
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
        };
        Self {
            command: head(command, COMMAND_CHARS),
            exit_code,
            failed: is_error || exit_code.is_some_and(|code| code != 0),
            output: tail(&text, OUTPUT_CHARS),
        }
    }

    /// Only a command that ran to the end and returned 0 proves anything.
    pub(crate) fn passed(&self) -> bool {
        !self.failed && self.exit_code == Some(0)
    }

    pub(crate) fn render(&self) -> String {
        let status = match self.exit_code {
            Some(code) => format!("exit {code}"),
            None if self.failed => "failed".to_owned(),
            None => "no exit code".to_owned(),
        };
        let mut text = format!("$ {}\n[{status}]", self.command);
        if !self.output.is_empty() {
            text.push('\n');
            text.push_str(&self.output);
        }
        text
    }
}

impl Evidence {
    pub(crate) fn shorten(&mut self) {
        for command in &mut self.commands {
            command.output.clear();
        }
        self.report = head(&self.report, 500);
        self.changes = head(&self.changes, 500);
    }

    pub(crate) fn render(&self) -> String {
        let mut text = String::new();
        let report = if self.report.is_empty() { "(none)" } else { &self.report };
        let _ = write!(text, "\nOperator's report:\n{report}\n");
        if self.unchanged {
            text.push_str("\nFiles: nothing changed since the previous check.\n");
        } else if !self.changes.is_empty() {
            let _ = write!(text, "\nFiles:\n{}\n", self.changes);
        } else if !self.edited.is_empty() {
            let _ = write!(text, "\nFiles edited: {}\n", self.edited.join(", "));
        } else {
            text.push_str("\nFiles: no changes.\n");
        }
        if self.commands.is_empty() {
            text.push_str("\nCommands: none.\n");
        } else {
            text.push_str("\nCommands, oldest first:\n");
            if self.earlier_commands > 0 {
                let _ = writeln!(text, "({} earlier ones left out)", self.earlier_commands);
            }
            for command in &self.commands {
                let _ = writeln!(text, "{}", command.render());
            }
        }
        text
    }
}

/// Filled while the Operator runs, so an interrupted segment keeps its record.
#[derive(Debug, Default)]
pub(crate) struct SegmentLog {
    /// The Supervisor's tool call that runs the segment.
    call: String,
    calls: AtomicU32,
    tools: Mutex<Tools>,
}

#[derive(Debug, Default)]
struct Tools {
    seen: HashSet<String>,
    commands: Vec<CommandRun>,
    edited: BTreeSet<String>,
    stop: Option<String>,
    /// Every tool call of the segment in the order it appeared.
    order: Vec<String>,
}

impl SegmentLog {
    pub(crate) fn for_call(id: &str) -> Self {
        Self {
            call: id.to_owned(),
            ..Self::default()
        }
    }

    pub(crate) fn call(&self) -> &str {
        &self.call
    }

    /// The 1-based position of a call, assigned when it first appears.
    pub(crate) fn sequence(&self, id: &str) -> usize {
        let mut tools = self.lock();
        if let Some(at) = tools.order.iter().position(|seen| seen == id) {
            return at + 1;
        }
        tools.order.push(id.to_owned());
        tools.order.len()
    }

    pub(crate) fn model_call(&self, number: usize) {
        self.calls.store(number as u32, Ordering::Relaxed);
    }

    pub(crate) fn calls(&self) -> u32 {
        self.calls.load(Ordering::Relaxed)
    }

    pub(crate) fn stopped(&self, reason: Option<&str>) {
        self.lock().stop = reason.map(str::to_owned);
    }

    pub(crate) fn stop_reason(&self) -> Option<String> {
        self.lock().stop.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Tools> {
        self.tools.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// A result can be reported twice, so calls are keyed by their ID.
    pub(crate) fn tool(&self, id: &str, name: &str, input: &Value, output: &str, failed: bool) {
        let mut tools = self.lock();
        if !tools.seen.insert(id.to_owned()) {
            return;
        }
        match name {
            "Bash" | "PowerShell" => {
                let command = input["command"].as_str().unwrap_or_default();
                tools.commands.push(CommandRun::new(command, output, failed));
            }
            "Write" | "Edit" | "MultiEdit" | "ApplyPatch" | "NotebookEdit" if !failed => {
                let path = ["file_path", "path", "notebook_path"]
                    .iter()
                    .find_map(|key| input[key].as_str())
                    .unwrap_or("(patch)");
                tools.edited.insert(path.to_owned());
            }
            _ => {}
        }
    }

    pub(crate) fn evidence(&self, report: &str) -> Evidence {
        let tools = self.lock();
        let earlier = tools.commands.len().saturating_sub(COMMANDS);
        Evidence {
            report: tail(report, REPORT_CHARS),
            commands: tools.commands[earlier..].to_vec(),
            earlier_commands: earlier,
            edited: tools.edited.iter().take(100).cloned().collect(),
            ..Default::default()
        }
    }
}

async fn git(workspace: &Path, args: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::new("git");
    command
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-c", "core.quotePath=false"])
        .args(args)
        .current_dir(workspace)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The commit a task starts from and the paths that were already changed.
pub(crate) async fn baseline(workspace: &Path) -> (Option<String>, Vec<String>) {
    let commit = git(workspace, &["rev-parse", "HEAD"])
        .await
        .map(|text| text.trim().to_owned());
    let changed = git(workspace, &["status", "--porcelain"])
        .await
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.get(3..))
        .take(200)
        .map(str::to_owned)
        .collect();
    (commit, changed)
}

/// Adds what `git` shows. Outside a repository the edited files remain.
pub(crate) async fn add_changes(
    evidence: &mut Evidence,
    workspace: &Path,
    base: Option<&str>,
    already_changed: &[String],
    previous: Option<&str>,
) {
    let Some(base) = base else { return };
    let diff = ["diff", "--no-ext-diff", "--no-textconv"];
    let args = |extra: &[&'static str]| -> Vec<String> {
        diff.iter()
            .chain(extra)
            .map(|arg| (*arg).to_owned())
            .chain([base.to_owned()])
            .collect()
    };
    let (full, stat) = (args(&["--binary"]), args(&["--stat=100"]));
    let full: Vec<_> = full.iter().map(String::as_str).collect();
    let stat: Vec<_> = stat.iter().map(String::as_str).collect();
    let untracked_args = ["ls-files", "--others", "--exclude-standard"];
    let (Some(full), Some(stat), Some(untracked)) = tokio::join!(
        git(workspace, &full),
        git(workspace, &stat),
        git(workspace, &untracked_args),
    ) else {
        return;
    };
    let mut hash = Sha256::new();
    hash.update(full.as_bytes());
    for path in untracked.lines() {
        hash.update(path.as_bytes());
        if let Ok(meta) = std::fs::metadata(workspace.join(path)) {
            hash.update(meta.len().to_le_bytes());
            let modified = meta.modified().ok();
            let since = modified.and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
            hash.update(since.unwrap_or_default().as_nanos().to_le_bytes());
        }
    }
    let fingerprint = format!("{:x}", hash.finalize());
    evidence.unchanged = previous == Some(fingerprint.as_str());
    evidence.fingerprint = Some(fingerprint);
    let mut changes = head(stat.trim_end(), CHANGES_CHARS);
    let new: Vec<_> = untracked.lines().take(50).collect();
    if !new.is_empty() {
        let _ = write!(changes, "\nNew files: {}", new.join(", "));
    }
    if !changes.trim().is_empty() && !already_changed.is_empty() {
        let shown: Vec<_> = already_changed.iter().take(20).map(String::as_str).collect();
        let _ = write!(
            changes,
            "\nAlready changed before the task ({}): {}",
            already_changed.len(),
            shown.join(", ")
        );
    }
    evidence.changes = changes.trim().to_owned();
}
