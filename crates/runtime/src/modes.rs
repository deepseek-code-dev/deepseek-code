//! Mode profiles stored in `<data dir>/config/modes.json`.
//!
//! A mode controls which tools, MCP servers and skills are active during
//! sessions. The built-in modes are always present: `code` is the default and
//! inherits everything enabled globally, `bash` offers only Bash, and `pi`
//! offers only Bash, Read, Edit and Write. `toolscript` offers one JS entry point.
//!
//! A project can switch single items on or off over its mode, see [`project`].
pub mod project;

use self::project::{Kind, ProjectOverrides};
use crate::mcp::states::{self as mcp_states, McpState};
use crate::mcp::tool_executor::normalize_name;
use crate::skills::states::{self as skill_states, SkillState};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const DEFAULT_MODE_ID: &str = "code";
const BASH_MODE_ID: &str = "bash";
const PI_MODE_ID: &str = "pi";
const TOOLSCRIPT_MODE_ID: &str = "toolscript";
pub const PHONE_MODE_ID: &str = "phone";
const FILE_NAME: &str = "modes.json";

/// How the built-in phone mode uses a tool. Only the wording lives here; what
/// keeps a caller from misusing a tool is fixed in the telephone code.
const PHONE_INSTRUCTIONS: &[(&str, &str)] = &[
    ("Read", "Look at the project's files only for questions about this project."),
    (
        "WebSearch",
        "You can search the web in this call, even if an earlier answer or note said you could not. For weather, news, prices, opening hours or any other current public fact, call WebSearch before answering. Answer in one or two spoken sentences, without addresses or links.",
    ),
];

fn default_mode_id() -> String {
    DEFAULT_MODE_ID.to_owned()
}

/// Which tools or MCP servers a mode enables.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ResourceFilter {
    /// Inherit all globally enabled resources.
    #[default]
    All,
    /// Enable only the listed resource IDs / skill names.
    Selected {
        #[serde(default)]
        items: Vec<String>,
    },
}

impl ResourceFilter {
    pub fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    pub fn selected(items: impl IntoIterator<Item = String>) -> Self {
        let mut unique: Vec<String> = items
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        unique.sort();
        Self::Selected { items: unique }
    }

    pub fn selected_items(&self) -> Option<&[String]> {
        match self {
            Self::All => None,
            Self::Selected { items } => Some(items),
        }
    }

    pub fn allows_exact(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Selected { items } => items.iter().any(|item| item == name),
        }
    }

    pub fn allows_mcp_server(&self, server: &str) -> bool {
        match self {
            Self::All => true,
            Self::Selected { items } => {
                let target = normalize_name(server);
                items.iter().any(|item| normalize_name(item) == target)
            }
        }
    }

    fn normalize(&mut self) {
        if let Self::Selected { items } = self {
            let unique: BTreeSet<String> = items
                .drain(..)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            *items = unique.into_iter().collect();
        }
    }
}

/// Skills can follow global defaults with exceptions. Keep this separate from
/// tool and MCP allowlists so those never interpret an exclusion as `all`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum SkillPolicy {
    #[default]
    All,
    Selected {
        #[serde(default)]
        items: BTreeSet<String>,
    },
    Excluded {
        #[serde(default)]
        items: BTreeSet<String>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillFilter {
    #[serde(flatten)]
    pub policy: SkillPolicy,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    states: BTreeMap<String, SkillState>,
}

impl SkillFilter {
    pub fn selected(items: impl IntoIterator<Item = String>) -> Self {
        Self {
            policy: SkillPolicy::Selected {
                items: items.into_iter().collect(),
            },
            ..Self::default()
        }
    }

    fn normalize(&mut self) {
        let items = match &mut self.policy {
            SkillPolicy::All => return,
            SkillPolicy::Selected { items } | SkillPolicy::Excluded { items } => items,
        };
        *items = items
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        if matches!(&self.policy, SkillPolicy::Excluded { items } if items.is_empty()) {
            self.policy = SkillPolicy::All;
        }
    }

    pub fn effective(&self, name: &str, global: SkillState, locked: bool) -> SkillState {
        if locked {
            return global;
        }
        match &self.policy {
            SkillPolicy::Selected { items } if !items.contains(name) => return SkillState::Off,
            SkillPolicy::Excluded { items } if items.contains(name) => return SkillState::Off,
            _ => {}
        }
        self.states.get(name).copied().unwrap_or_else(|| {
            if global == SkillState::Off && matches!(self.policy, SkillPolicy::Selected { .. }) {
                SkillState::User
            } else {
                global
            }
        })
    }

    /// A checkbox changes membership, not the user's chosen invocation style.
    pub fn toggle(&mut self, name: &str, enabled: bool, global: SkillState) {
        match &mut self.policy {
            SkillPolicy::All if !enabled => {
                self.policy = SkillPolicy::Excluded {
                    items: BTreeSet::from([name.to_owned()]),
                };
            }
            SkillPolicy::All => {}
            SkillPolicy::Excluded { items } => {
                if enabled {
                    items.remove(name);
                    if items.is_empty() {
                        self.policy = SkillPolicy::All;
                    }
                } else {
                    items.insert(name.to_owned());
                }
            }
            SkillPolicy::Selected { items } => {
                if enabled {
                    items.insert(name.to_owned());
                } else {
                    items.remove(name);
                }
            }
        }
        if enabled && self.effective(name, global, false) == SkillState::Off {
            self.states.insert(name.to_owned(), SkillState::User);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub mcp_servers: ResourceFilter,
    #[serde(default)]
    pub skills: SkillFilter,
    /// Built-in tools and the user's own tools, by exact name. MCP tools follow
    /// `mcp_servers`.
    #[serde(default)]
    pub tools: ResourceFilter,
    /// What this mode adds to a tool's description, by tool name. An empty text
    /// removes what a built-in mode adds. See [`ModeConfig::instruction`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_instructions: BTreeMap<String, String>,
    /// The workspace's own switches, which win over the lists above. Filled in
    /// for one workspace and never saved with the mode.
    #[serde(skip)]
    pub project: ProjectOverrides,
}

impl ModeConfig {
    pub fn default_code() -> Self {
        Self {
            id: DEFAULT_MODE_ID.to_owned(),
            name: "Code".to_owned(),
            description: "Default coding mode".to_owned(),
            mcp_servers: ResourceFilter::All,
            skills: SkillFilter::default(),
            tools: ResourceFilter::All,
            tool_instructions: BTreeMap::new(),
            project: ProjectOverrides::default(),
        }
    }

    /// A built-in mode with a fixed set of tools and no MCP servers or skills.
    fn with_only_tools(id: &str, name: &str, description: &str, tools: &[&str]) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            description: description.to_owned(),
            mcp_servers: ResourceFilter::selected([]),
            skills: SkillFilter::selected([]),
            tools: ResourceFilter::selected(tools.iter().map(|tool| (*tool).to_owned())),
            tool_instructions: BTreeMap::new(),
            project: ProjectOverrides::default(),
        }
    }

    /// The built-in modes as shipped, in display order.
    fn builtins() -> Vec<Self> {
        vec![
            Self::default_code(),
            Self::with_only_tools(BASH_MODE_ID, "Bash", "Only the Bash tool", &["Bash"]),
            Self::with_only_tools(
                PI_MODE_ID,
                "Pi",
                "Only Bash, Read, Edit and Write",
                &["Bash", "Read", "Edit", "Write"],
            ),
            Self {
                // Servers remain available to tools.mcp, never as direct schemas.
                mcp_servers: ResourceFilter::All,
                ..Self::with_only_tools(
                    TOOLSCRIPT_MODE_ID,
                    "ToolScript",
                    "Only ToolScript; call allowed tools from JavaScript",
                    &["ToolScript"],
                )
            },
            Self::with_only_tools(
                PHONE_MODE_ID,
                "Phone",
                "Used by every telephone call: project files and web search",
                &["Read", "WebSearch"],
            ),
        ]
    }

    pub fn is_builtin(&self) -> bool {
        [
            DEFAULT_MODE_ID,
            BASH_MODE_ID,
            PI_MODE_ID,
            TOOLSCRIPT_MODE_ID,
            PHONE_MODE_ID,
        ]
        .contains(&self.id.as_str())
    }

    /// How this mode wants `tool` used, in addition to its description.
    pub fn instruction(&self, tool: &str) -> Option<&str> {
        let text = match self.tool_instructions.get(tool) {
            Some(text) => text.trim(),
            None => {
                PHONE_INSTRUCTIONS
                    .iter()
                    .find(|(name, _)| self.id == PHONE_MODE_ID && *name == tool)?
                    .1
            }
        };
        (!text.is_empty()).then_some(text)
    }

    /// Every instruction of this mode, by tool name.
    pub fn instructions(&self) -> BTreeMap<&str, &str> {
        self.tool_instructions
            .keys()
            .map(String::as_str)
            .chain(PHONE_INSTRUCTIONS.iter().map(|(name, _)| *name))
            .filter_map(|name| Some((name, self.instruction(name)?)))
            .collect()
    }

    pub(crate) fn toolscript_only(&self) -> bool {
        self.id == TOOLSCRIPT_MODE_ID
            && matches!(self.tools.selected_items(), Some([name]) if name == "ToolScript")
    }

    /// The mode's own tool list with the project's switches applied. A mode that
    /// follows the global settings stays `All`: the switches apply on top of
    /// those settings instead.
    pub fn tool_filter(&self) -> ResourceFilter {
        use crate::services::customization::{is_file_edit_member, FILE_EDIT_TOOL_NAME};
        let Some(items) = self.tools.selected_items() else {
            return ResourceFilter::All;
        };
        let mut items = items.to_vec();
        for (name, on) in &self.project.tools {
            items.retain(|item| {
                item != name && !(name == FILE_EDIT_TOOL_NAME && is_file_edit_member(item))
            });
            if *on {
                items.push(name.clone());
            }
        }
        ResourceFilter::selected(items)
    }

    pub fn offers_tool(&self, name: &str) -> bool {
        self.project
            .get(Kind::Tool, name)
            .unwrap_or_else(|| self.tools.allows_exact(name))
    }

    /// Whether any MCP server can be active. A mode that follows the global
    /// settings counts as having some.
    pub fn has_mcp_servers(&self) -> bool {
        let Some(items) = self.mcp_servers.selected_items() else {
            return true;
        };
        self.project.mcp_servers.values().any(|on| *on)
            || items
                .iter()
                .any(|id| self.project.get(Kind::Mcp, id) != Some(false))
    }

    /// What the model is told when this mode limits the tools. The built-in
    /// prompt names tools that such a mode leaves out.
    pub fn tool_guidance(&self) -> Option<String> {
        let filter = self.tool_filter();
        let tools = filter.selected_items()?;
        if self.toolscript_only() && self.offers_tool("ToolScript") {
            let extra: Vec<_> = tools
                .iter()
                .filter(|name| *name != "ToolScript")
                .map(|name| format!("`{name}`"))
                .collect();
            let text = concat!(
                "# Tools in this mode\nThe only direct tool is `ToolScript`. Use its `source` field ",
                "for JavaScript with top-level await and return. Example: `return (await tools.read('README.md',{limit:5})).content`. ",
                "Use `return (await tools.list()).filter(t=>t.nested)` to discover available calls and ",
                "`return await tools.schema('Bash')` to check native arguments. No ToolLoad or Skill calls. ",
                "Use the corresponding tools.* methods for other tool instructions. Keep normal permissions, ",
                "read existing files before edits, and return only the fields needed."
            );
            return Some(if extra.is_empty() {
                text.into()
            } else {
                text.replace(
                    "The only direct tool is `ToolScript`. Use its",
                    &format!(
                        "The direct tools are `ToolScript` and {}. Use ToolScript's",
                        extra.join(", ")
                    ),
                )
            });
        }
        // FileEdit can expand to different concrete tools for each session.
        let mut names: Vec<_> = tools
            .iter()
            .map(String::as_str)
            .filter(|name| {
                *name != "FileEdit" && !crate::services::customization::is_file_edit_member(name)
            })
            .collect();
        if names.len() != tools.len() {
            names.push("file editing (only the tools offered with this request)");
        }
        let list = if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        };
        Some(format!(
            "# Tools in this mode\nThe user chose the `{}` mode, which limits the built-in tools to: {list}. Instructions elsewhere that name any other built-in tool do not apply. Do the same work with the tools you have; for example, read, search and edit files through Bash when no dedicated tool is available.",
            self.id
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModesStore {
    #[serde(default = "default_mode_id")]
    pub active_mode: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workspace_modes: BTreeMap<String, String>,
    #[serde(default)]
    pub modes: Vec<ModeConfig>,
}

impl Default for ModesStore {
    fn default() -> Self {
        Self {
            active_mode: DEFAULT_MODE_ID.to_owned(),
            workspace_modes: BTreeMap::new(),
            modes: ModeConfig::builtins(),
        }
    }
}

/// Normalize a workspace path into a stable lookup key across invocations.
pub fn normalize_workspace_key(workspace: &Path) -> String {
    let resolved = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let raw = resolved.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let mut normalized = stripped.replace('\\', "/");
    while normalized.len() > 1 && normalized.ends_with('/') {
        // Keep Windows drive root like "C:/" intact.
        if normalized.len() == 3 && normalized.as_bytes()[1] == b':' {
            break;
        }
        normalized.pop();
    }
    #[cfg(windows)]
    {
        normalized = normalized.to_lowercase();
    }
    normalized
}

impl ModesStore {
    pub fn normalize(&mut self) {
        let mut seen = BTreeSet::new();
        let mut builtins = ModeConfig::builtins();
        let mut custom = Vec::new();
        for mut mode in self.modes.drain(..) {
            mode.id = mode.id.trim().to_owned();
            if mode.id.is_empty() || !seen.insert(mode.id.clone()) {
                continue;
            }
            mode.name = mode.name.trim().to_owned();
            if mode.name.is_empty() {
                mode.name = mode.id.clone();
            }
            mode.description = mode.description.trim().to_owned();
            mode.mcp_servers.normalize();
            mode.skills.normalize();
            mode.tools.normalize();
            match builtins.iter_mut().find(|builtin| builtin.id == mode.id) {
                Some(builtin) => *builtin = mode,
                None => custom.push(mode),
            }
        }
        custom.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        builtins.extend(custom);
        self.modes = builtins;

        let active = self.active_mode.trim();
        if !self.modes.iter().any(|m| m.id == active) {
            self.active_mode = DEFAULT_MODE_ID.to_owned();
        } else if self.active_mode != active {
            self.active_mode = active.to_owned();
        }
        let valid_ids: BTreeSet<&str> = self.modes.iter().map(|m| m.id.as_str()).collect();
        self.workspace_modes
            .retain(|k, v| !k.trim().is_empty() && valid_ids.contains(v.as_str()));
    }

    pub fn active(&self) -> &ModeConfig {
        self.modes
            .iter()
            .find(|m| m.id == self.active_mode)
            .or_else(|| self.modes.iter().find(|m| m.id == DEFAULT_MODE_ID))
            .expect("ModesStore always contains the built-in code mode")
    }

    pub fn active_for_workspace(&self, workspace: Option<&Path>) -> &ModeConfig {
        if let Some(ws) = workspace {
            let key = normalize_workspace_key(ws);
            // A session worktree lives inside the repository's .git directory
            // and keeps the mode of the repository it came from.
            let repository = key
                .split_once("/.git/desktop-worktrees/")
                .map(|(root, _)| root);
            let mode_id = self
                .workspace_modes
                .get(&key)
                .or_else(|| self.workspace_modes.get(repository?));
            if let Some(mode_id) = mode_id {
                if let Some(mode) = self.get(mode_id) {
                    return mode;
                }
            }
        }
        self.active()
    }

    pub fn active_id_for_workspace(&self, workspace: Option<&Path>) -> &str {
        self.active_for_workspace(workspace).id.as_str()
    }

    pub fn get(&self, id: &str) -> Option<&ModeConfig> {
        self.modes.iter().find(|m| m.id == id)
    }

    pub fn find(&self, query: &str) -> Option<&ModeConfig> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        self.modes
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(q))
            .or_else(|| self.modes.iter().find(|m| m.name.eq_ignore_ascii_case(q)))
    }
}

/// Generate a clean mode ID from a display name.
pub fn slugify_id(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

/// Load modes from `<data dir>/config/modes.json`.
/// Missing, unreadable, or malformed files fall back cleanly to the default
/// `code` mode.
pub fn load(data_dir: &Path) -> ModesStore {
    let path = crate::data_layout::DataLayout::from_root(data_dir).config_file(FILE_NAME);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ModesStore::default(),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Ignoring unreadable modes config");
            return ModesStore::default();
        }
    };
    let mut store: ModesStore = match serde_json::from_str(&text) {
        Ok(store) => store,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "Ignoring invalid modes config");
            return ModesStore::default();
        }
    };
    store.normalize();
    store
}

/// Atomically persist modes to `<data dir>/config/modes.json`.
pub fn save(data_dir: &Path, store: &ModesStore) -> Result<()> {
    let mut normalized = store.clone();
    normalized.normalize();
    let layout = crate::data_layout::DataLayout::from_root(data_dir);
    std::fs::create_dir_all(layout.config_root())
        .with_context(|| format!("Creating {}", layout.config_root().display()))?;
    let path = layout.config_file(FILE_NAME);
    let mut bytes = serde_json::to_vec_pretty(&normalized)?;
    bytes.push(b'\n');
    use std::io::Write;
    let mut staged = tempfile::NamedTempFile::new_in(layout.config_root())?;
    staged.write_all(&bytes)?;
    staged.as_file().sync_all()?;
    staged
        .persist(&path)
        .map_err(|e| e.error)
        .with_context(|| format!("Writing {}", path.display()))?;
    Ok(())
}

pub fn active_mode(data_dir: &Path) -> ModeConfig {
    active_mode_for_workspace(data_dir, None)
}

pub fn active_mode_id(data_dir: &Path) -> String {
    active_mode_id_for_workspace(data_dir, None)
}

pub fn active_mode_for_workspace(data_dir: &Path, workspace: Option<&Path>) -> ModeConfig {
    let mut mode = load(data_dir).active_for_workspace(workspace).clone();
    mode.project = project::load(data_dir, workspace);
    mode
}

/// The mode of every telephone call about `project`, whatever mode the sessions
/// of that project use. The project's own switches apply to calls as well.
pub fn phone_mode(data_dir: &Path, project: &Path) -> ModeConfig {
    let store = load(data_dir);
    let mut mode = store.get(PHONE_MODE_ID).expect("built-in phone mode").clone();
    mode.project = project::load(data_dir, Some(project));
    mode
}

/// Changes what a mode adds to one tool's description. `None` restores the
/// built-in text, and an empty text removes it.
pub fn set_tool_instruction(
    data_dir: &Path,
    mode: &str,
    tool: &str,
    text: Option<&str>,
) -> Result<ModeConfig> {
    let mut store = load(data_dir);
    let id = store.find(mode).with_context(|| format!("No such mode: {mode}"))?.id.clone();
    let found = store.modes.iter_mut().find(|m| m.id == id).expect("found above");
    match text {
        Some(text) => found.tool_instructions.insert(tool.to_owned(), text.trim().to_owned()),
        None => found.tool_instructions.remove(tool),
    };
    let updated = found.clone();
    save(data_dir, &store)?;
    Ok(updated)
}

pub fn active_mode_id_for_workspace(data_dir: &Path, workspace: Option<&Path>) -> String {
    load(data_dir).active_id_for_workspace(workspace).to_owned()
}

pub fn set_active_mode(data_dir: &Path, query: &str) -> Result<ModeConfig> {
    let mut store = load(data_dir);
    let found = store
        .find(query)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Unknown mode {query:?}"))?;
    store.active_mode = found.id.clone();
    save(data_dir, &store)?;
    Ok(found)
}

pub fn set_workspace_mode(data_dir: &Path, workspace: &Path, query: &str) -> Result<ModeConfig> {
    let mut store = load(data_dir);
    let found = store
        .find(query)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Unknown mode {query:?}"))?;
    let key = normalize_workspace_key(workspace);
    store.workspace_modes.insert(key, found.id);
    save(data_dir, &store)?;
    Ok(active_mode_for_workspace(data_dir, Some(workspace)))
}

/// Whether `server_id` is enabled under `mode` given its global `config_enabled` flag.
pub fn effective_mcp_enabled(mode: &ModeConfig, server_id: &str, config_enabled: bool) -> bool {
    if let Some(on) = mode.project.get(Kind::Mcp, server_id) {
        return on;
    }
    match &mode.mcp_servers {
        ResourceFilter::All => config_enabled,
        ResourceFilter::Selected { .. } => mode.mcp_servers.allows_mcp_server(server_id),
    }
}

/// Enable or disable one MCP server strictly within `workspace`'s active mode
/// (without mutating global `mcp-servers.json` or other modes). When the project
/// has its own switch for the server, that switch is changed instead: the mode
/// would have no effect here.
pub fn set_mode_mcp_enabled(
    data_dir: &Path,
    workspace: &Path,
    server_id: &str,
    enabled: bool,
    currently_enabled_servers: &[String],
) -> Result<ModeConfig> {
    let own = project::load(data_dir, Some(workspace));
    if own.get(Kind::Mcp, server_id).is_some() {
        project::set(data_dir, workspace, Kind::Mcp, server_id, Some(enabled))?;
        return Ok(active_mode_for_workspace(data_dir, Some(workspace)));
    }
    let mut store = load(data_dir);
    let active_id = store.active_id_for_workspace(Some(workspace)).to_owned();
    let mode = store
        .modes
        .iter_mut()
        .find(|m| m.id == active_id)
        .expect("ModesStore always contains active mode");
    let mut selected: BTreeSet<String> = match &mode.mcp_servers {
        ResourceFilter::All => currently_enabled_servers.iter().cloned().collect(),
        ResourceFilter::Selected { items } => items.iter().cloned().collect(),
    };
    let target_norm = normalize_name(server_id);
    if enabled {
        if !selected.iter().any(|s| normalize_name(s) == target_norm) {
            selected.insert(server_id.to_owned());
        }
    } else {
        selected.retain(|s| normalize_name(s) != target_norm);
    }
    mode.mcp_servers = ResourceFilter::selected(selected);
    save(data_dir, &store)?;
    Ok(active_mode_for_workspace(data_dir, Some(workspace)))
}

/// Change one named mode without switching workspaces or writing global states.
/// `None` restores the previous invocation style when toggling a checkbox on.
pub fn set_mode_skill_state(
    data_dir: &Path,
    query: &str,
    name: &str,
    bundled: bool,
    state: Option<SkillState>,
) -> Result<ModeConfig> {
    let mut store = load(data_dir);
    let mut mode = store
        .find(query)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Unknown mode {query:?}"))?;
    let stored = skill_states::load(data_dir);
    let global = skill_states::effective_in(&stored, name, bundled);
    let enabled = state != Some(SkillState::Off);
    ensure!(
        !skill_states::is_tool_guide(name, bundled),
        "{name} is a global tool guide; use /skills state {name} STATE without --mode"
    );
    ensure!(
        !enabled || skill_states::stored_in(&stored, name, bundled) != Some(SkillState::Off),
        "{name} is off globally; use /skills state {name} user without --mode first"
    );
    mode.skills.toggle(name, enabled, global);
    if let Some(state) = state.filter(|_| enabled) {
        mode.skills.states.remove(name);
        if mode.skills.effective(name, global, false) != state {
            mode.skills.states.insert(name.to_owned(), state);
        }
    }
    let saved = store
        .modes
        .iter_mut()
        .find(|m| m.id == mode.id)
        .expect("matched mode");
    saved.skills = mode.skills.clone();
    save(data_dir, &store)?;
    Ok(mode)
}

/// Add a tool to, or remove it from, the tool list of `workspace`'s active
/// mode. A mode without its own list follows the global tool settings, which
/// the caller changes instead.
pub fn set_mode_tool_enabled(
    data_dir: &Path,
    workspace: &Path,
    tool: &str,
    enabled: bool,
) -> Result<ModeConfig> {
    let mut store = load(data_dir);
    let active_id = store.active_id_for_workspace(Some(workspace)).to_owned();
    let mode = store
        .modes
        .iter_mut()
        .find(|m| m.id == active_id)
        .expect("ModesStore always contains active mode");
    let ResourceFilter::Selected { items } = &mut mode.tools else {
        bail!("Mode '{active_id}' follows the global tool settings");
    };
    if tool == crate::services::customization::FILE_EDIT_TOOL_NAME {
        items.retain(|item| {
            item != tool && !crate::services::customization::is_file_edit_member(item)
        });
    } else {
        items.retain(|item| item != tool);
    }
    if enabled {
        items.push(tool.to_owned());
    }
    mode.tools.normalize();
    save(data_dir, &store)?;
    Ok(active_mode_for_workspace(data_dir, Some(workspace)))
}

pub fn upsert_mode(data_dir: &Path, mut mode: ModeConfig) -> Result<ModeConfig> {
    mode.name = mode.name.trim().to_owned();
    ensure!(!mode.name.is_empty(), "Mode name cannot be empty");
    mode.id = if mode.id.trim().is_empty() {
        slugify_id(&mode.name)
    } else {
        slugify_id(&mode.id)
    };
    ensure!(
        !mode.id.is_empty(),
        "Mode ID must contain at least one letter or digit"
    );
    mode.description = mode.description.trim().to_owned();
    mode.mcp_servers.normalize();
    mode.skills.normalize();
    mode.tools.normalize();

    let mut store = load(data_dir);
    if let Some(existing) = store.modes.iter_mut().find(|m| m.id == mode.id) {
        *existing = mode.clone();
    } else {
        store.modes.push(mode.clone());
    }
    save(data_dir, &store)?;
    Ok(mode)
}

pub fn delete_mode(data_dir: &Path, id: &str) -> Result<()> {
    let id = id.trim();
    let mut store = load(data_dir);
    if store.get(id).is_some_and(ModeConfig::is_builtin) {
        bail!("Cannot delete built-in '{id}' mode");
    }
    let before = store.modes.len();
    store.modes.retain(|m| m.id != id);
    ensure!(store.modes.len() < before, "Unknown mode {id:?}");
    if store.active_mode == id {
        store.active_mode = DEFAULT_MODE_ID.to_owned();
    }
    save(data_dir, &store)
}

/// Effective MCP state for `server` under `mode` and stored global `states`.
pub fn effective_mcp_state(
    mode: &ModeConfig,
    stored: &BTreeMap<String, McpState>,
    server: &str,
) -> McpState {
    match mode.project.get(Kind::Mcp, server) {
        Some(false) => return McpState::Off,
        Some(true) => {
            return match mcp_states::effective(stored, server) {
                McpState::Off => McpState::User,
                state => state,
            }
        }
        None => {}
    }
    match &mode.mcp_servers {
        ResourceFilter::All => mcp_states::effective(stored, server),
        ResourceFilter::Selected { .. } => {
            if mode.mcp_servers.allows_mcp_server(server) {
                match mcp_states::effective(stored, server) {
                    McpState::Off => McpState::User,
                    state => state,
                }
            } else {
                McpState::Off
            }
        }
    }
}

/// Build an effective MCP state map for a set of discovered MCP tool names,
/// applying the active mode on top of global `mcp-states.json`.
pub fn effective_mcp_states_for_tools<'a>(
    data_dir: &Path,
    tool_names: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<String, McpState> {
    effective_mcp_states_for_tools_in_workspace(data_dir, None, tool_names)
}

/// Build an effective MCP state map for a set of discovered MCP tool names,
/// applying the active mode for `workspace` on top of global `mcp-states.json`.
pub fn effective_mcp_states_for_tools_in_workspace<'a>(
    data_dir: &Path,
    workspace: Option<&Path>,
    tool_names: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<String, McpState> {
    let stored = mcp_states::load(data_dir);
    let mode = active_mode_for_workspace(data_dir, workspace);
    if mode.mcp_servers.is_all() && mode.project.mcp_servers.is_empty() {
        return stored;
    }
    let mut servers: BTreeSet<String> = stored.keys().cloned().collect();
    for tool in tool_names {
        if let Some(server) = mcp_states::server_of(tool) {
            servers.insert(server.to_owned());
        }
    }
    servers
        .into_iter()
        .map(|server| {
            let state = effective_mcp_state(&mode, &stored, &server);
            (server, state)
        })
        .collect()
}

/// Effective skill state for `name` under `mode` and stored global `states`.
pub fn effective_skill_state(
    mode: &ModeConfig,
    stored: &BTreeMap<String, SkillState>,
    name: &str,
    bundled: bool,
) -> SkillState {
    let global = skill_states::effective_in(stored, name, bundled);
    let guide = skill_states::is_tool_guide(name, bundled);
    let locked = guide || skill_states::stored_in(stored, name, bundled) == Some(SkillState::Off);
    let inherited = mode.skills.effective(name, global, locked);
    match mode.project.get(Kind::Skill, name).filter(|_| !guide) {
        None => inherited,
        Some(false) => SkillState::Off,
        // Keep the invocation style the mode or the global setting has.
        Some(true) if inherited != SkillState::Off => inherited,
        Some(true) if global != SkillState::Off => global,
        Some(true) => SkillState::User,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_mode_is_code_with_all_resources() {
        let dir = tempfile::tempdir().unwrap();
        let store = load(dir.path());
        assert_eq!(store.active_mode, "code");
        let ids: Vec<_> = store.modes.iter().map(|mode| mode.id.as_str()).collect();
        assert_eq!(ids, ["code", "bash", "pi", "toolscript", "phone"]);
        assert_eq!(store.active().id, "code");
        assert!(store.active().is_builtin());
        assert!(store.active().mcp_servers.is_all());
        assert_eq!(store.active().skills, SkillFilter::default());
        assert!(store.active().tools.is_all());
        assert!(store.active().tool_guidance().is_none());
    }

    #[test]
    fn create_switch_edit_and_delete_custom_mode() {
        let dir = tempfile::tempdir().unwrap();
        let created = upsert_mode(
            dir.path(),
            ModeConfig {
                id: String::new(),
                name: "Research Mode".into(),
                description: "Docs and web only".into(),
                mcp_servers: ResourceFilter::selected(["github".into()]),
                skills: SkillFilter::selected(["deep-research".into(), "docx".into()]),
                tools: ResourceFilter::All,
                tool_instructions: BTreeMap::new(),
                project: ProjectOverrides::default(),
            },
        )
        .unwrap();
        assert_eq!(created.id, "research-mode");

        let switched = set_active_mode(dir.path(), "research-mode").unwrap();
        assert_eq!(switched.id, "research-mode");
        assert_eq!(active_mode_id(dir.path()), "research-mode");

        // Built-in code mode cannot be deleted.
        for id in ["code", "bash", "pi", "toolscript", "phone"] {
            assert!(delete_mode(dir.path(), id).is_err());
        }

        // Deleting active custom mode falls back to code.
        delete_mode(dir.path(), "research-mode").unwrap();
        assert_eq!(active_mode_id(dir.path()), "code");
        assert_eq!(load(dir.path()).modes.len(), 5);
    }

    #[test]
    fn effective_mcp_and_skill_states_respect_selected_filter() {
        let mode = ModeConfig {
            id: "focus".into(),
            name: "Focus".into(),
            description: String::new(),
            mcp_servers: ResourceFilter::selected(["my.server".into()]),
            skills: SkillFilter::selected(["docx".into()]),
            tools: ResourceFilter::All,
            tool_instructions: BTreeMap::new(),
            project: ProjectOverrides::default(),
        };
        let mut mcp_stored = BTreeMap::new();
        mcp_stored.insert("my.server".into(), McpState::OnDemand);
        mcp_stored.insert("other".into(), McpState::User);
        // Normalized server name matches too ('.' -> '_').
        assert_eq!(
            effective_mcp_state(&mode, &mcp_stored, "my_server"),
            McpState::OnDemand
        );
        assert_eq!(effective_mcp_state(&mode, &mcp_stored, "other"), McpState::Off);
        assert_eq!(
            effective_mcp_state(&mode, &mcp_stored, "unlisted"),
            McpState::Off
        );

        let mut skill_stored = BTreeMap::new();
        assert_eq!(
            effective_skill_state(&mode, &skill_stored, "docx", true),
            SkillState::User
        );
        skill_stored.insert("docx".into(), SkillState::Off);
        skill_stored.insert("simplify".into(), SkillState::User);
        assert_eq!(
            effective_skill_state(&mode, &skill_stored, "docx", true),
            SkillState::Off
        );
        assert_eq!(
            effective_skill_state(&mode, &skill_stored, "simplify", false),
            SkillState::Off
        );
    }

    #[test]
    fn skill_exceptions_follow_new_skills_and_preserve_invocation_style() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let change = |state| set_mode_skill_state(data, "Code", "demo", false, state).unwrap();
        change(Some(SkillState::UserOnly));
        change(Some(SkillState::Off));
        let code = active_mode(data);
        let stored = skill_states::load(data);
        assert!(stored.is_empty());
        assert_eq!(
            serde_json::to_value(&code.skills).unwrap(),
            serde_json::json!({
                "type": "excluded", "items": ["demo"], "states": {"demo": "user-only"}
            })
        );
        assert_eq!(
            effective_skill_state(&code, &stored, "demo", false),
            SkillState::Off
        );
        assert_eq!(
            effective_skill_state(&code, &stored, "later", false),
            SkillState::User
        );
        assert_eq!(
            effective_skill_state(&code, &stored, "docx", true),
            SkillState::Off
        );
        change(None);
        let code = active_mode(data);
        assert_eq!(code.skills.policy, SkillPolicy::All);
        assert_eq!(
            effective_skill_state(&code, &stored, "demo", false),
            SkillState::UserOnly
        );
        change(Some(SkillState::User));
        assert_eq!(active_mode(data).skills, SkillFilter::default());
    }

    #[test]
    fn mode_writes_respect_global_off_and_do_not_switch_workspaces() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let update = |name, state| set_mode_skill_state(data, "pi", name, true, Some(state));
        update("docx", SkillState::Always).unwrap();
        let before = load(data);
        let pi = before.get("pi").unwrap();
        assert_eq!(
            effective_skill_state(pi, &BTreeMap::new(), "docx", true),
            SkillState::Always
        );
        skill_states::set(data, "docx", SkillState::Off).unwrap();
        skill_states::set(data, "dc-im-larksuite-bot-docs", SkillState::Off).unwrap();
        assert_eq!(
            effective_skill_state(pi, &skill_states::load(data), "docx", true),
            SkillState::Off
        );
        for name in ["docx", "dc-im-larksuite-docs", "dc-vault"] {
            assert!(update(name, SkillState::User).is_err());
        }
        assert_eq!(before, load(data));
        assert_eq!(before.active(), &ModeConfig::default_code());
        assert!(before.workspace_modes.is_empty());
    }

    #[test]
    fn active_mode_filters_discovered_skills_and_mcp_tool_states() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let workspace = dir.path().join("workspace");
        let skills_dir = workspace.join(".claude").join("skills");
        std::fs::create_dir_all(skills_dir.join("alpha")).unwrap();
        std::fs::create_dir_all(skills_dir.join("beta")).unwrap();
        std::fs::write(
            skills_dir.join("alpha").join("SKILL.md"),
            "---\nname: alpha\ndescription: Alpha skill\n---\nDo alpha\n",
        )
        .unwrap();
        std::fs::write(
            skills_dir.join("beta").join("SKILL.md"),
            "---\nname: beta\ndescription: Beta skill\n---\nDo beta\n",
        )
        .unwrap();

        // Default code mode exposes both workspace skills.
        let discovered_default = crate::skills::discovery::discover(&data, &workspace).unwrap();
        assert!(discovered_default.contains_key("alpha"));
        assert!(discovered_default.contains_key("beta"));

        // Create and activate a mode that enables only skill `alpha` and MCP `gh`.
        upsert_mode(
            &data,
            ModeConfig {
                id: "focused".into(),
                name: "Focused".into(),
                description: String::new(),
                mcp_servers: ResourceFilter::selected(["gh".into()]),
                skills: SkillFilter::selected(["alpha".into()]),
                tools: ResourceFilter::All,
                tool_instructions: BTreeMap::new(),
                project: ProjectOverrides::default(),
            },
        )
        .unwrap();
        set_active_mode(&data, "focused").unwrap();

        let discovered_focused = crate::skills::discovery::discover(&data, &workspace).unwrap();
        assert!(discovered_focused.contains_key("alpha"));
        assert!(!discovered_focused.contains_key("beta"));

        let mcp_states = effective_mcp_states_for_tools(
            &data,
            ["mcp__gh__list_issues", "mcp__fs__read_file"],
        );
        assert_eq!(
            crate::mcp::states::effective(&mcp_states, "gh"),
            McpState::User
        );
        assert_eq!(
            crate::mcp::states::effective(&mcp_states, "fs"),
            McpState::Off
        );
    }

    #[test]
    fn remembers_mode_independently_per_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let project_a = dir.path().join("project-a");
        let project_b = dir.path().join("project-b");
        std::fs::create_dir_all(&project_a).unwrap();
        std::fs::create_dir_all(&project_b).unwrap();

        upsert_mode(
            &data,
            ModeConfig {
                id: "research".into(),
                name: "Research".into(),
                description: String::new(),
                mcp_servers: ResourceFilter::selected(["gh".into()]),
                skills: SkillFilter::selected(["alpha".into()]),
                tools: ResourceFilter::All,
                tool_instructions: BTreeMap::new(),
                project: ProjectOverrides::default(),
            },
        )
        .unwrap();

        // Both projects default to `code`.
        assert_eq!(active_mode_id_for_workspace(&data, Some(&project_a)), "code");
        assert_eq!(active_mode_id_for_workspace(&data, Some(&project_b)), "code");

        // Switch project A to `research`; project B stays `code`.
        set_workspace_mode(&data, &project_a, "research").unwrap();
        assert_eq!(
            active_mode_id_for_workspace(&data, Some(&project_a)),
            "research"
        );
        assert_eq!(active_mode_id_for_workspace(&data, Some(&project_b)), "code");

        // Deleting `research` resets project A cleanly back to `code`.
        delete_mode(&data, "research").unwrap();
        assert_eq!(active_mode_id_for_workspace(&data, Some(&project_a)), "code");
    }

    #[test]
    fn disabling_mcp_or_skill_in_code_mode_is_isolated_from_android_mode() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let proj_code = dir.path().join("proj-code");
        let proj_android = dir.path().join("proj-android");
        std::fs::create_dir_all(&proj_code).unwrap();
        std::fs::create_dir_all(&proj_android).unwrap();

        upsert_mode(
            &data,
            ModeConfig {
                id: "android".into(),
                name: "Android".into(),
                description: "Android dev".into(),
                mcp_servers: ResourceFilter::selected(["mobile-mcp".into()]),
                skills: SkillFilter::selected(["android-skill".into()]),
                tools: ResourceFilter::All,
                tool_instructions: BTreeMap::new(),
                project: ProjectOverrides::default(),
            },
        )
        .unwrap();
        set_workspace_mode(&data, &proj_android, "android").unwrap();

        // Disable mobile-mcp and android-skill while in `code` mode.
        set_mode_mcp_enabled(
            &data,
            &proj_code,
            "mobile-mcp",
            false,
            &["mobile-mcp".into(), "github".into()],
        )
        .unwrap();
        set_mode_skill_state(&data, "code", "android-skill", false, Some(SkillState::Off)).unwrap();

        let code_mode = active_mode_for_workspace(&data, Some(&proj_code));
        let android_mode = active_mode_for_workspace(&data, Some(&proj_android));

        assert!(!effective_mcp_enabled(&code_mode, "mobile-mcp", true));
        assert!(effective_mcp_enabled(&code_mode, "github", true));
        // Even if global config_enabled were false, android mode still enables mobile-mcp.
        assert!(effective_mcp_enabled(&android_mode, "mobile-mcp", false));
        assert!(!effective_mcp_enabled(&android_mode, "github", true));

        let skill_states = BTreeMap::new();
        assert_eq!(
            effective_skill_state(&code_mode, &skill_states, "android-skill", false),
            SkillState::Off
        );
        assert_eq!(
            effective_skill_state(&android_mode, &skill_states, "android-skill", false),
            SkillState::User
        );
    }

    #[test]
    fn builtin_tool_modes_survive_edits_and_files_without_a_tool_list() {
        let dir = tempfile::tempdir().unwrap();
        let layout = crate::data_layout::DataLayout::from_root(dir.path());
        std::fs::create_dir_all(layout.config_root()).unwrap();
        // Written before modes had tools: the mode inherits, and the built-in
        // modes appear beside it.
        std::fs::write(
            layout.config_file(FILE_NAME),
            r#"{"active_mode":"old","modes":[{"id":"old","name":"Old"}]}"#,
        )
        .unwrap();
        let store = load(dir.path());
        assert!(store.active().tools.is_all());
        assert_eq!(
            store.get("bash").unwrap().tools,
            ResourceFilter::selected(["Bash".into()])
        );
        let pi = store.get("pi").unwrap().clone();
        assert_eq!(
            pi.tools.selected_items().unwrap(),
            ["Bash", "Edit", "Read", "Write"]
        );
        assert!(!pi.mcp_servers.allows_mcp_server("gh"));
        assert_eq!(pi.skills, SkillFilter::selected([]));

        let workspace = dir.path().join("project");
        std::fs::create_dir_all(&workspace).unwrap();
        assert!(set_mode_tool_enabled(dir.path(), &workspace, "Grep", true).is_err());
        set_workspace_mode(dir.path(), &workspace, "pi").unwrap();
        set_mode_tool_enabled(dir.path(), &workspace, "Grep", true).unwrap();
        set_mode_tool_enabled(dir.path(), &workspace, "Write", false).unwrap();
        let edited = active_mode_for_workspace(dir.path(), Some(&workspace));
        assert_eq!(
            edited.tools.selected_items().unwrap(),
            ["Bash", "Edit", "Grep", "Read"]
        );
        assert!(edited
            .tool_guidance()
            .unwrap()
            .contains("Bash, Grep, Read, file editing (only the tools offered with this request)"));
        // A session worktree of the repository keeps its mode.
        let worktree = workspace.join(".git/desktop-worktrees/task");
        std::fs::create_dir_all(&worktree).unwrap();
        assert_eq!(active_mode_id_for_workspace(dir.path(), Some(&worktree)), "pi");
    }

    #[test]
    fn a_project_switch_wins_over_the_mode_and_everything_else_is_inherited() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let (own, other) = (root.path().join("own"), root.path().join("other"));
        let worktree = own.join(".git/desktop-worktrees/task");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let set = |kind, name: &str, on| project::set(&data, &own, kind, name, on).unwrap();
        let mode = |workspace: &Path| active_mode_for_workspace(&data, Some(workspace));
        let mut stored = BTreeMap::from([("gh".to_owned(), McpState::Off)]);
        stored.insert("fs".into(), McpState::OnDemand);
        let skills = BTreeMap::from([("off".to_owned(), SkillState::Off)]);

        // `code` follows the global settings; the project switches both ways.
        for (kind, name, on) in [
            (Kind::Mcp, "my.gh", true),
            (Kind::Mcp, "fs", false),
            (Kind::Skill, "off", true),
            (Kind::Skill, "plain", false),
        ] {
            set(kind, name, Some(on));
        }
        for workspace in [&own, &worktree] {
            let mode = mode(workspace);
            // The normalized server name finds the same switch.
            assert_eq!(effective_mcp_state(&mode, &stored, "my_gh"), McpState::User);
            assert!(effective_mcp_enabled(&mode, "my.gh", false));
            assert_eq!(effective_mcp_state(&mode, &stored, "fs"), McpState::Off);
            assert!(!effective_mcp_enabled(&mode, "fs", true));
            let skill = |name| effective_skill_state(&mode, &skills, name, false);
            assert_eq!(skill("off"), SkillState::User);
            assert_eq!(skill("plain"), SkillState::Off);
            assert_eq!(skill("unset"), SkillState::User);
        }
        let states =
            effective_mcp_states_for_tools_in_workspace(&data, Some(&own), ["mcp__fs__read"]);
        assert_eq!(states.get("fs"), Some(&McpState::Off));
        let inherited = mode(&other);
        assert!(inherited.project.is_empty());
        assert!(effective_mcp_enabled(&inherited, "fs", true));
        assert_eq!(effective_skill_state(&inherited, &skills, "off", false), SkillState::Off);

        // In a mode with its own lists too, and after switching modes.
        set(Kind::Tool, "Grep", Some(true));
        set(Kind::Tool, "FileEdit", Some(false));
        let pi = set_workspace_mode(&data, &own, "pi").unwrap();
        assert_eq!(pi.tool_filter().selected_items().unwrap(), ["Bash", "Grep", "Read"]);
        assert!(pi.offers_tool("Grep") && pi.has_mcp_servers());
        assert!(pi.tool_guidance().unwrap().contains("limits the built-in tools to: Bash, Grep, Read."));
        assert!(effective_mcp_enabled(&pi, "my.gh", false));
        assert!(!effective_mcp_enabled(&pi, "other", true));
        // The mode itself is unchanged, so other projects keep it.
        assert_eq!(load(&data).get("pi").unwrap().tools.selected_items().unwrap().len(), 4);

        // Changing a switched item in this project changes the switch.
        let after = set_mode_mcp_enabled(&data, &own, "my.gh", false, &[]).unwrap();
        assert!(!after.has_mcp_servers());
        assert!(load(&data).get("pi").unwrap().mcp_servers.selected_items().unwrap().is_empty());

        // Back to the mode, and no entry stays behind.
        for (kind, name) in [
            (Kind::Mcp, "my_gh"),
            (Kind::Mcp, "fs"),
            (Kind::Skill, "off"),
            (Kind::Skill, "plain"),
            (Kind::Tool, "Grep"),
            (Kind::Tool, "FileEdit"),
        ] {
            set(kind, name, None);
        }
        assert!(mode(&own).project.is_empty());

        // A damaged file is never overwritten.
        let file = crate::data_layout::DataLayout::from_root(&data)
            .config_file("project-overrides.json");
        assert!(!std::fs::read_to_string(&file).unwrap().contains("own"));
        std::fs::write(&file, "{").unwrap();
        assert!(mode(&own).project.is_empty());
        assert!(project::set(&data, &own, Kind::Tool, "Grep", Some(true)).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{");
    }

    #[test]
    fn toolscript_stays_the_script_entry_point_with_an_extra_direct_tool() {
        let root = tempfile::tempdir().unwrap();
        set_workspace_mode(root.path(), root.path(), "toolscript").unwrap();
        project::set(root.path(), root.path(), Kind::Tool, "Read", Some(true)).unwrap();
        let mode = active_mode_for_workspace(root.path(), Some(root.path()));
        assert!(mode.toolscript_only());
        let text = mode.tool_guidance().unwrap();
        assert!(text.contains("The direct tools are `ToolScript` and `Read`.") && text.contains("tools.schema"));
        project::set(root.path(), root.path(), Kind::Tool, "ToolScript", Some(false)).unwrap();
        let mode = active_mode_for_workspace(root.path(), Some(root.path()));
        assert!(mode.tool_guidance().unwrap().contains("tools to: Read."));
    }

    #[test]
    fn the_phone_mode_has_its_own_tools_and_wording() {
        let root = tempfile::tempdir().unwrap();
        let (data, project) = (root.path().join("data"), root.path().join("project"));
        std::fs::create_dir_all(&project).unwrap();
        set_workspace_mode(&data, &project, "bash").unwrap();
        let phone = phone_mode(&data, &project);
        assert!(phone.is_builtin() && phone.offers_tool("WebSearch") && !phone.offers_tool("Bash"));
        assert!(phone.instruction("WebSearch").unwrap().contains("spoken sentences"));
        // No other mode gets the telephone wording.
        assert!(load(&data).get("code").unwrap().instructions().is_empty());

        set_tool_instruction(&data, "code", "WebSearch", Some("Cite every source.")).unwrap();
        set_tool_instruction(&data, "phone", "WebSearch", Some("Always say the date.")).unwrap();
        set_tool_instruction(&data, "phone", "Read", Some("")).unwrap();
        let phone = phone_mode(&data, &project);
        assert_eq!(phone.instructions(), BTreeMap::from([("WebSearch", "Always say the date.")]));
        let code = load(&data).get("code").unwrap().clone();
        assert_eq!(code.instruction("WebSearch"), Some("Cite every source."));
        // Restoring brings the shipped text back, also after later updates.
        set_tool_instruction(&data, "phone", "WebSearch", None).unwrap();
        assert!(phone_mode(&data, &project).instruction("WebSearch").unwrap().contains("weather"));
        assert!(set_tool_instruction(&data, "nothing", "Read", None).is_err());

        // A project can refuse a tool on the telephone too.
        project::set(&data, &project, Kind::Tool, "WebSearch", Some(false)).unwrap();
        assert!(!phone_mode(&data, &project).offers_tool("WebSearch"));
    }
}
