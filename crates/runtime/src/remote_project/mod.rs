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
mod compact;
mod context;
pub mod mcp;
pub(crate) mod protocol;

pub(crate) use client::{call, call_shell};
pub(crate) use client::shell;
pub use client::{browse, copy_plan, copy_progress, prepare, CopyPlan, unknown_host_key, user_command, view, Folder};
pub use context::{refresh, refresh_files};
pub(crate) use context::known_files;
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
    "ListSessions",
    "SessionSend",
];

/// Values of the `host` parameter of the tools below.
pub(crate) const LOCAL: &str = "local";
pub(crate) const REMOTE: &str = "remote";

/// Tools that can work on either computer. Everything that changes files or
/// runs commands stays on the host.
pub(crate) fn takes_host(tool: &str) -> bool {
    matches!(tool, "Read" | "Grep" | "Glob" | "Browser")
}

/// Offers the choice of the computer, in a remote project only.
pub(crate) fn add_host(tools: &mut [crate::tools::ToolDefinition], target: &str) {
    let property = |description: &str| {
        json!({"type":"string","enum":[LOCAL, REMOTE],"description":description})
    };
    for tool in tools.iter_mut().filter(|tool| takes_host(&tool.name)) {
        let properties = &mut tool.input_schema["properties"];
        if tool.name == "Browser" {
            properties["host"] = property(&format!("Which browser to use. \"local\" (default) is on the user's computer. \"remote\" is on the project's host `{target}`: use it for that host's localhost pages, debugging ports and attached devices. Each has its own task and pages. Vault and sign-in links work only with \"local\"."));
            continue;
        }
        properties["host"] = property(&format!("Which computer the path is on: \"remote\" is the project's host `{target}`, \"local\" the user's computer (absolute path only). Omit it for project files, and for dcl's own data directory, which is found on the user's computer."));
        for key in ["files", "searches"] {
            if let Some(entry) = properties.get_mut(key).and_then(|list| list.pointer_mut("/items/properties")) {
                entry["host"] = property("As the top-level host, for this entry; one call can use both computers.");
            }
        }
    }
}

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

/// Named hosts of an SSH configuration; patterns are not hosts.
fn aliases(config: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in config.lines() {
        let mut words = line.split_whitespace();
        if words.next().is_some_and(|word| word.eq_ignore_ascii_case("host")) {
            for name in words.filter(|name| !name.contains(['*', '?', '!', '"'])) {
                if !found.iter().any(|known| known == name) {
                    found.push(name.to_owned());
                }
            }
        }
    }
    found
}

/// Hosts named in `~/.ssh/config`.
pub fn ssh_aliases() -> Vec<String> {
    let config = dirs::home_dir()
        .and_then(|home| std::fs::read_to_string(home.join(".ssh/config")).ok())
        .unwrap_or_default();
    aliases(&config)
}

/// Hosts to offer: used before, saved connections, then `~/.ssh/config`.
pub fn hosts(data_dir: &Path) -> Result<Vec<String>> {
    let mut found: Vec<String> = Vec::new();
    let recent = Project::recent(data_dir, None).into_iter().map(|(host, _)| host);
    let saved = crate::tools::connections::list(data_dir, true)?.into_iter().map(|saved| saved.name);
    for name in recent.chain(saved).chain(ssh_aliases()) {
        if !found.contains(&name) {
            found.push(name);
        }
    }
    Ok(found)
}

/// Opens a folder on a host whose key is known, with what the first screen
/// needs from there.
pub async fn open(data_dir: &Path, host: &str, folder: &str) -> Result<Project> {
    // The host resolves links, so one folder is always the same project.
    let folder = browse(data_dir, host, folder).await?.path;
    let project = Project::open(data_dir, host, &folder)?;
    let (facts, files) = tokio::join!(refresh(&project.local), refresh_files(&project.local));
    facts?;
    if let Err(error) = files {
        tracing::warn!(%error, "Listing the files of the remote project");
    }
    Ok(project)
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

    /// Every folder that was opened, on any host.
    pub fn known(data_dir: &Path) -> Vec<Self> {
        std::fs::read_dir(base(data_dir))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| std::fs::read_dir(entry.path()).ok())
            .flat_map(|entries| entries.flatten())
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| Self::within(data_dir, &entry.path()))
            .collect()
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

    /// The local data directory the record of this project is in.
    fn data_dir(&self) -> Option<&Path> {
        self.local.ancestors().nth(3)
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
        let mut known: Vec<_> = Project::known(data.path()).iter().map(Project::label).collect();
        known.sort();
        assert_eq!(known, ["box:/srv/app", "other:/srv/app"]);
        let hosts = hosts(data.path()).unwrap();
        assert!(["box", "other"].iter().all(|name| hosts.iter().filter(|h| h == name).count() == 1));
    }

    #[test]
    fn ssh_configuration_names_hosts() {
        let config = "Host a b\n  HostName x\nhost *.lan c !d\n# Host e\nHost a";
        assert_eq!(aliases(config), ["a", "b", "c"]);
    }

    #[cfg(unix)]
    #[test]
    fn panels_show_the_files_and_changes_of_the_host_folder() {
        let folder = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let mut git = std::process::Command::new("git");
            git.arg("-C").arg(folder.path()).args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"]);
            assert!(git.args(args).output().unwrap().status.success());
        };
        std::fs::write(folder.path().join("a.txt"), "old\n").unwrap();
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-qm", "first"]);
        std::fs::write(folder.path().join("a.txt"), "needle\n").unwrap();
        let view = |name: &str, path: &str, query: &str| {
            agent::view(folder.path().canonicalize().unwrap(), name, "r1".into(), path.into(), query)
        };
        for (name, path, query, expected) in [
            ("tree", "", "", "a.txt"),
            ("read", "a.txt", "", "needle"),
            ("search", "", "needle", "\"rootId\":\"r1\""),
            ("diff", "a.txt", "", "+needle"),
            ("changes", "", "", "a.txt"),
            ("change", "a.txt", "", "-old"),
        ] {
            let shown = view(name, path, query).unwrap().to_string();
            assert!(shown.contains(expected), "{name}: {shown}");
        }
        assert!(view("read", "../outside", "").is_err());
        assert!(view("delete", "a.txt", "").is_err());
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
