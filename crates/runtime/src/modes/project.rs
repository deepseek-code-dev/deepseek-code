//! What one project switches on or off, over its mode and the global settings.
//!
//! An item without an entry follows the mode. The file belongs to the data
//! directory, never to the project: a cloned repository must not be able to
//! enable a tool, an MCP server or a skill for itself.
use crate::mcp::tool_executor::normalize_name;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

const FILE_NAME: &str = "project-overrides.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tool,
    Mcp,
    Skill,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Mcp => "mcp",
            Self::Skill => "skill",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectOverrides {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, bool>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub mcp_servers: BTreeMap<String, bool>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub skills: BTreeMap<String, bool>,
}

impl ProjectOverrides {
    fn items(&self, kind: Kind) -> &BTreeMap<String, bool> {
        match kind {
            Kind::Tool => &self.tools,
            Kind::Mcp => &self.mcp_servers,
            Kind::Skill => &self.skills,
        }
    }

    /// `None` when the project leaves this item to its mode.
    pub fn get(&self, kind: Kind, name: &str) -> Option<bool> {
        let items = self.items(kind);
        items.get(name).copied().or_else(|| {
            let wanted = (kind == Kind::Mcp).then(|| normalize_name(name))?;
            let (_, on) = items.iter().find(|(id, _)| normalize_name(id) == wanted)?;
            Some(*on)
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = (Kind, &str, bool)> {
        [Kind::Tool, Kind::Mcp, Kind::Skill]
            .into_iter()
            .flat_map(|kind| {
                self.items(kind)
                    .iter()
                    .map(move |(name, on)| (kind, name.as_str(), *on))
            })
    }

    pub fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }

    fn set(&mut self, kind: Kind, name: &str, value: Option<bool>) {
        let items = match kind {
            Kind::Tool => &mut self.tools,
            Kind::Mcp => &mut self.mcp_servers,
            Kind::Skill => &mut self.skills,
        };
        if kind == Kind::Mcp {
            items.retain(|id, _| normalize_name(id) != normalize_name(name));
        }
        match value {
            Some(on) => items.insert(name.to_owned(), on),
            None => items.remove(name),
        };
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Store {
    projects: BTreeMap<String, ProjectOverrides>,
}

/// A session worktree lives inside the repository's .git directory and follows
/// the repository it came from.
fn key(workspace: &Path) -> String {
    let key = super::normalize_workspace_key(workspace);
    match key.split_once("/.git/desktop-worktrees/") {
        Some((root, _)) => root.to_owned(),
        None => key,
    }
}

fn read(data_dir: &Path) -> Result<Store> {
    let path = crate::data_layout::DataLayout::from_root(data_dir).config_file(FILE_NAME);
    match std::fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("Invalid {}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
        Err(error) => Err(error).with_context(|| format!("Reading {}", path.display())),
    }
}

/// The overrides of `workspace`. A damaged file is reported and ignored, as
/// `modes.json` is; [`set`] refuses to overwrite it.
pub fn load(data_dir: &Path, workspace: Option<&Path>) -> ProjectOverrides {
    let Some(workspace) = workspace else {
        return ProjectOverrides::default();
    };
    match read(data_dir) {
        Ok(store) if store.projects.is_empty() => ProjectOverrides::default(),
        Ok(mut store) => store.projects.remove(&key(workspace)).unwrap_or_default(),
        Err(error) => {
            tracing::warn!(%error, "Ignoring project overrides");
            ProjectOverrides::default()
        }
    }
}

/// `None` makes the item follow the mode again.
pub fn set(
    data_dir: &Path,
    workspace: &Path,
    kind: Kind,
    name: &str,
    value: Option<bool>,
) -> Result<()> {
    let mut store = read(data_dir)?;
    let key = key(workspace);
    let mut project = store.projects.remove(&key).unwrap_or_default();
    project.set(kind, name, value);
    if !project.is_empty() {
        store.projects.insert(key, project);
    }
    let layout = crate::data_layout::DataLayout::from_root(data_dir);
    std::fs::create_dir_all(layout.config_root())
        .with_context(|| format!("Creating {}", layout.config_root().display()))?;
    let path = layout.config_file(FILE_NAME);
    let mut staged = tempfile::NamedTempFile::new_in(layout.config_root())?;
    serde_json::to_writer_pretty(&mut staged, &store)?;
    staged.as_file().sync_all()?;
    staged
        .persist(&path)
        .map_err(|e| e.error)
        .with_context(|| format!("Writing {}", path.display()))?;
    Ok(())
}
