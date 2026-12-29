//! What the prompt says about the remote project. It is read at the start of a
//! turn and kept beside the local stand-in, where synchronous readers find it.
use super::{client, protocol::Work, Project};
use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

const FILE: &str = "context.json";
const MAX_SKILL_FILE: u64 = 256 * 1024;
const MAX_SKILL_FILES: usize = 400;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Facts {
    environment: String,
    git: Option<String>,
    instructions: Vec<Instruction>,
    /// Skill definitions, relative to the project folder.
    skills: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Instruction {
    path: PathBuf,
    local: bool,
    content: String,
    sha256: String,
}

/// Runs on the remote host.
#[cfg(unix)]
pub(super) fn collect(root: &Path) -> Result<Facts> {
    let instructions = crate::project_instructions::load_all(None, root)?
        .into_iter()
        .map(|item| Instruction {
            path: item.path,
            local: item.scope == crate::project_instructions::Scope::Local,
            content: item.content,
            sha256: item.sha256,
        })
        .collect();
    let mut skills = Vec::new();
    for scope in [".claude", ".agents"] {
        for kind in ["skills", "commands"] {
            definitions(root, &root.join(scope).join(kind), 0, &mut skills);
        }
    }
    Ok(Facts {
        environment: crate::prompt::environment_reminder(Some(root)),
        git: crate::services::git_snapshot::take(root),
        instructions,
        skills,
    })
}

#[cfg(unix)]
fn definitions(root: &Path, directory: &Path, depth: usize, out: &mut Vec<(String, String)>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= MAX_SKILL_FILES {
            return;
        }
        if path.is_dir() {
            if depth < 3 {
                definitions(root, &path, depth + 1, out);
            }
        } else if path.extension().is_some_and(|extension| extension == "md")
            && path.metadata().is_ok_and(|meta| meta.len() <= MAX_SKILL_FILE)
        {
            if let (Ok(relative), Ok(text)) =
                (path.strip_prefix(root), std::fs::read_to_string(&path))
            {
                out.push((relative.to_string_lossy().into_owned(), text));
            }
        }
    }
}

/// Reads the project's facts again. Does nothing for a local project.
pub async fn refresh(workspace: &Path) -> Result<()> {
    let Some(project) = Project::of(workspace) else {
        return Ok(());
    };
    let saved = std::fs::read(project.state(FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Facts>(&bytes).ok())
        .and_then(|facts| serde_json::to_value(facts).ok());
    let value = client::call_saved(&project, Work::Context, saved)
        .await
        .with_context(|| format!("Remote project {}", project.label()))?;
    let facts: Facts = serde_json::from_value(value)?;
    tokio::task::spawn_blocking(move || store(&project, &facts)).await?
}

const FILES: &str = "files.json";

/// Fetches the paths `@` completion offers. They may be a little old, so
/// nothing waits for this except the start of a session.
pub async fn refresh_files(workspace: &Path) -> Result<()> {
    let Some(project) = Project::of(workspace) else {
        return Ok(());
    };
    let saved = std::fs::read(project.state(FILES))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(serde_json::Value::is_array);
    let files = client::call_saved(&project, Work::Files, saved.clone()).await?;
    if saved.as_ref() == Some(&files) {
        return Ok(());
    }
    let temporary = project.state(&format!("{FILES}.{}", uuid::Uuid::new_v4()));
    std::fs::write(&temporary, serde_json::to_vec(&files)?)?;
    std::fs::rename(temporary, project.state(FILES))?;
    Ok(())
}

/// `None` for a local project.
pub(crate) fn known_files(workspace: &Path) -> Option<Vec<String>> {
    let project = Project::of(workspace)?;
    let bytes = std::fs::read(project.state(FILES)).unwrap_or_default();
    Some(serde_json::from_slice(&bytes).unwrap_or_default())
}

/// Only instruction text and skill definitions are copied. Project settings,
/// hooks and MCP servers would run commands on this computer, so a remote host
/// must not be able to supply them.
fn store(project: &Project, facts: &Facts) -> Result<()> {
    // Only these: `.agents` also holds the identity file of the project.
    for scope in [".claude/skills", ".claude/commands", ".agents/skills", ".agents/commands"] {
        match std::fs::remove_dir_all(project.local.join(scope)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    for (path, text) in &facts.skills {
        let relative = Path::new(path);
        let mut parts = relative.components();
        let allowed = matches!(parts.next(), Some(Component::Normal(scope)) if scope == ".claude" || scope == ".agents")
            && matches!(parts.next(), Some(Component::Normal(kind)) if kind == "skills" || kind == "commands")
            && parts.all(|part| matches!(part, Component::Normal(_)))
            && relative.extension().is_some_and(|extension| extension == "md");
        if !allowed {
            continue;
        }
        let path = project.local.join(relative);
        std::fs::create_dir_all(path.parent().context("Skill path")?)?;
        std::fs::write(path, text)?;
    }
    let temporary = project.state(&format!("{FILE}.{}", uuid::Uuid::new_v4()));
    std::fs::write(&temporary, serde_json::to_vec(facts)?)?;
    std::fs::rename(temporary, project.state(FILE))?;
    Ok(())
}

fn load(workspace: &Path) -> Option<(Project, Facts)> {
    let project = Project::of(workspace)?;
    let facts = std::fs::read(project.state(FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    Some((project, facts))
}

pub(crate) fn environment(workspace: &Path) -> Option<String> {
    let (project, facts) = load(workspace)?;
    let note = format!(
        " - Remote project: the project is on the host `{}`, reached over SSH. Bash, the file and search tools, Python, Node and LSP run there, and paths are paths on that host. MCP servers with a command run there too, unless the user keeps one local. WebSearch, WebFetch and MCP servers reached by URL run on the user's computer, so they can work when that host has no internet access. Browser runs on the user's computer as well: `localhost` and `127.0.0.1` in it are not that host, so for a page, debugging port or device that only the host can reach pass host:\"remote\", which runs the Browser on that host (it needs Chrome there; Vault values and login links stay with the local Browser). Files on the user's computer are not visible to Bash; Read, Glob and Grep reach them with host:\"local\" and an absolute path. dcl's own data directory, with memories and saved tool results, is on the user's computer, and these three tools find it there without host.",
        project.target
    );
    let text = if facts.environment.is_empty() {
        format!("<system-reminder>\n# Working environment\n - Primary working directory: {}\n</system-reminder>", project.root)
    } else {
        facts.environment
    };
    Some(match text.rfind("\n</system-reminder>") {
        Some(at) => format!("{}\n{note}{}", &text[..at], &text[at..]),
        None => format!("{text}\n{note}"),
    })
}

/// `None` for a local project, whose status is read directly.
pub(crate) fn git_status(workspace: &Path) -> Option<Option<String>> {
    load(workspace).map(|(_, facts)| facts.git)
}

pub(crate) fn instructions(
    workspace: &Path,
) -> Option<Vec<crate::project_instructions::Instruction>> {
    use crate::project_instructions::{Instruction, Scope};
    let (_, facts) = load(workspace)?;
    Some(
        facts
            .instructions
            .into_iter()
            .map(|item| Instruction {
                path: item.path,
                scope: if item.local { Scope::Local } else { Scope::Project },
                content: item.content,
                sha256: item.sha256,
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_supplies_skill_text_but_no_settings_or_outside_paths() {
        let data = tempfile::tempdir().unwrap();
        let project = Project::open(data.path(), "box", "/srv/app").unwrap();
        let skill = |path: &str| (path.to_owned(), "text".to_owned());
        let facts = Facts {
            skills: vec![
                skill(".agents/skills/build/SKILL.md"),
                skill(".claude/settings.json"),
                skill(".claude/commands/../../../../escape.md"),
                skill("/tmp/escape.md"),
                skill("AGENTS.md"),
            ],
            ..Default::default()
        };
        std::fs::create_dir_all(project.local.join(".agents")).unwrap();
        std::fs::write(project.local.join(".agents/project.json"), "identity").unwrap();
        store(&project, &facts).unwrap();
        assert!(project.local.join(".agents/skills/build/SKILL.md").is_file());
        assert!(!project.local.join(".claude").exists());
        assert!(!data.path().join("escape.md").exists());
        // A skill removed on the host disappears here too.
        store(&project, &Facts::default()).unwrap();
        assert!(!project.local.join(".agents/skills").exists());
        // The identity file of the project is not the host's to remove.
        assert!(project.local.join(".agents/project.json").is_file());
    }
}
