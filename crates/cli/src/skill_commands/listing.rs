//! Merge installed metadata into the slash resolver's winners, not vice versa.
use anyhow::{ensure, Context, Result};
use deepseek_code_core::{
    modes,
    runtime::RuntimePaths,
    services::plugins,
    skills::{discovery, states, Skill, SkillSource, SkillsManager},
};
use std::{collections::BTreeMap, path::Path};

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Entry {
    #[serde(flatten)]
    pub skill: Skill,
    // Installed skills can have a display name like "Legacy Fixture". The
    // resolver, not the display name, decides which slash command to invoke.
    pub command_name: String,
    installed: bool,
    state: &'static str,
    active_mode: String,
    mode_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    model_invocable: bool,
    user_invocable: bool,
}

impl Entry {
    pub fn invocation(&self, args: &[String]) -> Result<String> {
        if let Some(reason) = &self.disabled_reason {
            anyhow::bail!("{reason}");
        }
        ensure!(self.user_invocable, "Skill is not user-invocable");
        // Use normal slash dispatch (including permissions, shell and fork),
        // never paste a definition directly into a user prompt.
        Ok(format!("/{} {}", self.command_name, args.join(" ")))
    }
}

pub(super) fn mode_disabled_reason(name: &str, mode: &str, global: states::SkillState) -> String {
    // Use the slash name, never an arbitrary display name in a shell command.
    let safe = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
    };
    let hint = if safe(name) && safe(mode) {
        let state = match global {
            states::SkillState::Off => "user", // Off by default, not explicitly disabled.
            state => state.label(),
        };
        format!("To enable it here: dcl skills state --mode {mode} {name} {state}")
    } else {
        "Review this skill in /skills.".into()
    };
    format!(
        "Skill {name} is disabled in mode {mode} (global: {}). {hint}",
        global.label()
    )
}

/// Only exact slash names qualify; a display name or an ID is not a command.
pub async fn disabled_slash(paths: &RuntimePaths, workspace: &Path, word: &str) -> Option<String> {
    let name = word.strip_prefix('/')?;
    load(paths, workspace)
        .await
        .ok()?
        .into_iter()
        .find(|entry| entry.command_name == name)?
        .disabled_reason
}

pub fn find<'a>(entries: &'a [Entry], input: &str) -> Result<&'a Entry> {
    if let Some(entry) = entries
        .iter()
        .find(|e| e.command_name == input)
        .or_else(|| entries.iter().find(|e| e.skill.id == input))
    {
        return Ok(entry);
    }
    let mut matches = entries.iter().filter(|e| e.skill.name == input);
    let entry = matches.next().context("Skill not found")?;
    ensure!(
        matches.next().is_none(),
        "Ambiguous skill name; use commandName or id"
    );
    Ok(entry)
}

pub async fn load(paths: &RuntimePaths, workspace: &Path) -> Result<Vec<Entry>> {
    let root = &paths.data_dir;
    let manager = SkillsManager::with_path(root.join("skills"));
    let mut installed: BTreeMap<_, _> = manager
        .load_skills()
        .await?
        .into_iter()
        .filter_map(|s| Some((Path::new(s.source_dir.as_ref()?).join("SKILL.md"), s)))
        .collect();
    let mut commands = plugins::all_skill_commands(&crate::services::context(paths)?)?;
    commands.extend(discovery::discover_unfiltered(root, workspace));
    let stored = states::load(root);
    let mode = modes::active_mode_for_workspace(root, Some(workspace));
    let mut rows = BTreeMap::new();
    for (name, cmd) in &commands {
        let skill = if let Some(skill) = installed.remove(&cmd.path) {
            skill
        } else {
            // Project and plugin commands can be single Markdown files. Do not
            // traverse their parent directory as an installed skill tree.
            let source = if cmd.path.starts_with(workspace.join(".agents"))
                || cmd.path.starts_with(workspace.join(".claude"))
            {
                SkillSource::Project
            } else {
                SkillSource::Plugin
            };
            Skill {
                id: format!("{}:{name}", source.as_str()),
                name: name.clone(),
                description: cmd.description.clone(),
                content: Some(std::fs::read_to_string(&cmd.path)?),
                when_to_use: None,
                enabled: true,
                loaded_from: source.as_str().into(),
                source,
                source_dir: cmd
                    .path
                    .parent()
                    .map(|dir| dir.to_string_lossy().into_owned()),
                is_example: false,
                files: vec![],
                created_at: None,
                od_metadata: None,
            }
        };
        rows.insert(name.clone(), skill);
    }
    // Keep installed definitions disabled by frontmatter visible for management.
    for skill in installed.into_values() {
        if !skill.enabled {
            rows.entry(skill.name.clone()).or_insert(skill);
        }
    }
    states::apply_in_for_mode(
        &mut commands,
        &stored,
        Some(&discovery::bundled_dir(root)),
        &mode,
    );
    Ok(rows
        .into_iter()
        .map(|(name, mut skill)| {
            let bundled = skill.source == SkillSource::Bundled;
            let state = states::effective_in(&stored, &name, bundled);
            let command = commands.get(&name);
            let mode_enabled = skill.enabled && command.is_some();
            let disabled_reason = (!mode_enabled).then(|| {
                if !skill.enabled {
                    format!("Skill {name} is disabled in SKILL.md.")
                } else if states::stored_in(&stored, &name, bundled) == Some(states::SkillState::Off) {
                    format!("Skill {name} is disabled globally. Change its global state before enabling it in a mode.")
                } else {
                    mode_disabled_reason(&name, &mode.id, state)
                }
            });
            skill.enabled = state.enables(skill.enabled);
            Entry {
                skill,
                command_name: name,
                installed: true,
                state: state.label(),
                active_mode: mode.id.to_string(),
                mode_enabled,
                disabled_reason,
                model_invocable: mode_enabled
                    && mode.tools.allows_exact("Skill")
                    && command.is_some_and(|c| c.model_invocable()),
                user_invocable: mode_enabled && command.is_some_and(|c| c.user_invocable),
            }
        })
        .collect())
}
