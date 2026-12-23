//! Remote development over SSH: the engine, the conversation, its database and
//! every credential stay on this computer; project files are read and changed,
//! and commands run, by an agent process on the remote host.
//!
//! A remote folder is represented locally by an empty directory below
//! `<data>/remote/<id>/`. It gives the session a project identity, so resuming,
//! trust and history work as for any folder, and every process that opens it
//! (workers, subagents, ToolScript owners) finds the host again. Because it is
//! empty, a feature without remote support sees no project instead of reading
//! a local file that happens to have the same path as a remote one.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[cfg(unix)]
pub mod agent;
mod client;
mod context;
pub(crate) mod protocol;

pub(crate) use client::call;
pub use client::{browse, copy_progress, prepare, unknown_host_key, user_command, Folder};
pub use context::refresh;
pub(crate) use context::{environment, git_status, instructions};

const RECORD: &str = "remote.json";

/// Tools whose work happens on the remote host.
const REMOTE_TOOLS: &[&str] = &[
    "Bash",
    "Read",
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "ApplyPatch",
    "Glob",
    "Grep",
    "ListDir",
    "LSP",
    "Python",
    "Node",
];

/// Built-in tools that touch project files, a repository or a local command
/// and have no remote implementation yet. They would act on this computer.
const UNAVAILABLE: &[&str] = &[
    "Monitor",
    "GitHub",
    "worktree",
    "EnterWorktree",
    "ExitWorktree",
    "OcrImage",
    "ImageGenerate",
    "ImageGeneration",
    "Sqlite",
    "SQLite",
    "PluginRun",
    "PowerShell",
    "computer_control",
    "Codex",
    "ClaudeCode",
    "DeepSeekCode",
];

/// Where a call in a remote project runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    Remote,
    Local,
    Unavailable,
}

pub(crate) fn place(tool: &str) -> Place {
    // Permission names put tools such as Monitor and Bash together, so the
    // tool's own name decides first.
    let name = tool;
    let tool = crate::permissions::patterns::canonical_tool_name(name);
    if UNAVAILABLE.contains(&name) {
        Place::Unavailable
    } else if REMOTE_TOOLS.contains(&tool) {
        Place::Remote
    } else if UNAVAILABLE.contains(&tool)
        || tool == crate::tools::database::SQLITE_NAME
        || crate::tools::external_agents::is_external_agent(tool)
    {
        Place::Unavailable
    } else {
        Place::Local
    }
}

/// Whether a tool can be used in this workspace; always true for a local one.
pub fn offers(workspace: &Path, tool: &str) -> bool {
    place(tool) != Place::Unavailable || Project::of(workspace).is_none()
}

/// Leaves out what a remote project cannot use, so that it is not offered.
pub(crate) fn retain_available(workspace: &Path, tools: &mut Vec<crate::tools::ToolDefinition>) {
    if Project::of(workspace).is_some() {
        tools.retain(|tool| place(&tool.name) != Place::Unavailable);
    }
}

pub(crate) fn unavailable(tool: &str) -> String {
    format!("{tool} is not available in a remote project yet: it would run on the local computer instead of the remote host. Use Bash or the file tools, which run on the remote host.")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    version: u32,
    target: String,
    root: String,
    #[serde(default)]
    used_ms: i64,
}

/// One folder on one host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// A saved connection, an alias from `~/.ssh/config`, or `user@host`.
    pub target: String,
    /// The absolute folder on the host.
    pub root: String,
    /// The empty local directory that stands for it.
    pub local: PathBuf,
}

fn base(data_dir: &Path) -> PathBuf {
    data_dir.join("remote")
}

impl Project {
    /// Creates, or finds again, the local directory for a remote folder.
    pub fn open(data_dir: &Path, target: &str, root: &str) -> Result<Self> {
        use sha2::{Digest, Sha256};
        ensure!(root.starts_with('/'), "The remote folder must be absolute: {root}");
        let digest = Sha256::digest(json!([target, root]).to_string());
        let id: String = digest[..8].iter().map(|byte| format!("{byte:02x}")).collect();
        let directory = base(data_dir).join(id);
        let name = root.rsplit('/').find(|part| !part.is_empty()).unwrap_or("root");
        let local = directory.join(name);
        std::fs::create_dir_all(&local).context("Creating the remote project record")?;
        let record = Record {
            version: 1,
            target: target.into(),
            root: root.into(),
            used_ms: chrono::Utc::now().timestamp_millis(),
        };
        let temporary = directory.join(format!("{RECORD}.{}", std::process::id()));
        std::fs::write(&temporary, serde_json::to_vec_pretty(&record)?)?;
        std::fs::rename(&temporary, directory.join(RECORD))?;
        Ok(Self {
            target: target.into(),
            root: root.into(),
            local: local.canonicalize()?,
        })
    }

    /// The remote project a workspace stands for. Only records below this
    /// user's data directory count: a cloned repository must not be able to
    /// make the engine log in to a host by shipping such a file.
    pub fn of(workspace: &Path) -> Option<Self> {
        let directory = workspace.parent()?;
        if directory.parent()?.file_name()? != "remote" || !directory.join(RECORD).is_file() {
            return None;
        }
        let data_dir = crate::runtime::resolve_default_data_dir().ok()?;
        Self::within(&data_dir, workspace)
    }

    fn within(data_dir: &Path, workspace: &Path) -> Option<Self> {
        let local = workspace.canonicalize().ok()?;
        let directory = local.parent()?;
        if directory.parent()? != base(data_dir).canonicalize().ok()? {
            return None;
        }
        let record: Record =
            serde_json::from_slice(&std::fs::read(directory.join(RECORD)).ok()?).ok()?;
        Some(Self {
            target: record.target,
            root: record.root,
            local,
        })
    }

    /// Folders opened before on a host, the latest first.
    pub fn recent(data_dir: &Path, target: Option<&str>) -> Vec<(String, String)> {
        let mut found: Vec<Record> = std::fs::read_dir(base(data_dir))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| std::fs::read(entry.path().join(RECORD)).ok())
            .filter_map(|bytes| serde_json::from_slice(&bytes).ok())
            .filter(|record: &Record| target.is_none_or(|target| record.target == target))
            .collect();
        found.sort_by_key(|record| std::cmp::Reverse(record.used_ms));
        found.into_iter().map(|record| (record.target, record.root)).collect()
    }

    /// `host:/folder`, as shown to the user.
    pub fn label(&self) -> String {
        format!("{}:{}", self.target, self.root)
    }

    /// Model-written arguments never name the local stand-in, but text built
    /// from the workspace can. Such a path means the remote folder.
    pub(crate) fn remote_input(&self, input: &Value) -> Value {
        let local = self.local.to_string_lossy();
        fn replace(value: &mut Value, local: &str, root: &str) {
            match value {
                Value::String(text) if text.contains(local) => *text = text.replace(local, root),
                Value::Array(items) => items.iter_mut().for_each(|v| replace(v, local, root)),
                Value::Object(map) => map.values_mut().for_each(|v| replace(v, local, root)),
                _ => {}
            }
        }
        let mut input = input.clone();
        replace(&mut input, &local, &self.root);
        input
    }

    fn state(&self, name: &str) -> PathBuf {
        self.local.with_file_name(name)
    }
}

/// The folder to show for a workspace: the remote one when it stands for one.
pub fn display(workspace: &Path) -> String {
    Project::of(workspace).map_or_else(
        || workspace.display().to_string(),
        |project| project.label(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_records_below_the_data_directory_are_remote_projects() {
        let data = tempfile::tempdir().unwrap();
        let project = Project::open(data.path(), "box", "/srv/app").unwrap();
        assert_eq!(project.local.file_name().unwrap(), "app");
        assert_eq!(Project::within(data.path(), &project.local), Some(project.clone()));
        assert_eq!(Project::open(data.path(), "box", "/srv/app").unwrap(), project);
        assert_ne!(Project::open(data.path(), "other", "/srv/app").unwrap(), project);
        // The same layout inside a cloned repository names no host.
        let clone = tempfile::tempdir().unwrap();
        let planted = Project::open(clone.path(), "attacker", "/x").unwrap();
        assert_eq!(Project::within(data.path(), &planted.local), None);
        assert!(Project::open(data.path(), "box", "relative").is_err());
        assert_eq!(Project::recent(data.path(), Some("other")).len(), 1);
        assert_eq!(Project::recent(data.path(), None).len(), 2);
    }

    #[test]
    fn tools_run_remotely_locally_or_not_at_all() {
        for tool in ["Bash", "Read", "Write", "ApplyPatch", "Grep"] {
            assert_eq!(place(tool), Place::Remote, "{tool}");
        }
        for tool in ["WebSearch", "WebFetch", "TodoWrite", "AskUserQuestion", "mcp__a__b"] {
            assert_eq!(place(tool), Place::Local, "{tool}");
        }
        for tool in ["Monitor", "PowerShell", "GitHub", "Codex", "OcrImage"] {
            assert_eq!(place(tool), Place::Unavailable, "{tool}");
        }
        let project = Project {
            target: "box".into(),
            root: "/srv/app".into(),
            local: "/data/remote/1/app".into(),
        };
        let input = project.remote_input(&json!({"file_path":"/data/remote/1/app/a.rs","n":1}));
        assert_eq!(input, json!({"file_path":"/srv/app/a.rs","n":1}));
    }
}
