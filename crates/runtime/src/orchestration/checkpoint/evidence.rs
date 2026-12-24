//! What the host itself establishes for a check.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::path::Path;
use std::time::Duration;

const CHANGES_CHARS: usize = 4000;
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

/// What `git` shows against the commit the task started from. Everything else
/// the Operator did is in the conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    #[serde(default)]
    pub changes: String,
    /// Identifies the state of the files, to tell whether a segment moved it.
    /// `None` outside a repository.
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
        self.changes = head(&self.changes, 500);
    }

    pub(crate) fn render(&self) -> String {
        if self.fingerprint.is_none() {
            String::new()
        } else if self.unchanged {
            "Files: nothing changed since the previous check.\n".into()
        } else if self.changes.is_empty() {
            "Files: no changes.\n".into()
        } else {
            format!("Files:\n{}\n", self.changes)
        }
    }
}

async fn git(workspace: &Path, args: &[&str]) -> Option<String> {
    if crate::subprocess::off() {
        return None;
    }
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

pub(crate) async fn changes(
    workspace: &Path,
    base: Option<&str>,
    already_changed: &[String],
    previous: Option<&str>,
) -> Evidence {
    let Some(base) = base else {
        return Evidence::default();
    };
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
        return Evidence::default();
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
    Evidence {
        changes: changes.trim().to_owned(),
        unchanged: previous == Some(fingerprint.as_str()),
        fingerprint: Some(fingerprint),
    }
}
