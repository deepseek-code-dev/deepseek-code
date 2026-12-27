//! The reference CLI's startup safety prompts: trust a new folder before
//! its project settings and hooks load, and accept bypass mode once (which
//! trusts the folder as well).
use crate::terminal::picker::{Entry, Picker};
use anyhow::{bail, Result};
use deepseek_code_core::db::project_repo::{RecoveryTarget, WorkspaceRecovery};
use std::path::{Path, PathBuf};

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Answers {
    #[serde(default)]
    trusted_folders: Vec<PathBuf>,
    #[serde(default)]
    bypass_accepted: bool,
    #[serde(default)]
    full_access_accepted: bool,
}

fn file(data_dir: &Path) -> PathBuf {
    deepseek_code_core::data_layout::DataLayout::from_root(&data_dir)
        .config_file("startup-prompts.json")
}

fn load(data_dir: &Path) -> Answers {
    std::fs::read(file(data_dir)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn save(data_dir: &Path, answers: &Answers) -> Result<()> {
    let path = file(data_dir);
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(answers)?)?;
    Ok(())
}

/// Whether a folder, or one of its parents, was trusted before.
fn trusted(answers: &Answers, folder: &Path) -> bool {
    answers.trusted_folders.iter().any(|trusted| folder.starts_with(trusted))
}

fn pick(heading: &str, body: &str, choices: &[&str]) -> Result<Option<usize>> {
    let entries: Vec<_> = std::iter::once("No, exit")
        .chain(choices.iter().copied())
        .map(|title| Entry {
            title: title.into(),
            detail: String::new(),
        })
        .collect();
    let picker = Picker {
        heading,
        subtitle: Some(body),
        entries: &entries,
        search: false,
        hint: "Enter to confirm · Esc to cancel",
        selected: 0,
    };
    Ok(picker.run()?)
}

fn choose(heading: &str, body: &str, yes: &str) -> Result<bool> {
    Ok(pick(heading, body, &[yes])? == Some(1))
}

pub(crate) const RECOVERY_HEADING: &str = "Project directory was replaced";

/// A path-based startup answer (including Full Access) cannot authorize a
/// change of project identity. Show both directories and default to exit.
pub(crate) fn confirm_workspace_recovery(plan: &WorkspaceRecovery) -> Result<RecoveryTarget> {
    let mut body = format!(
        "Previous path: {:?}\nVerified original: {:?}\n\nSessions and memory stay with the original project at its new path.",
        plan.old_path(),
        plan.moved_path(),
    );
    if plan.can_create_new_project() {
        body.push_str("\nOnly the new project option trusts this folder. It starts with no history.");
        let choices = [
            "Reconnect original and trust this folder as a new project",
            "Update the original project's path and open it there",
        ];
        match pick(RECOVERY_HEADING, &body, &choices)? {
            Some(1) => return Ok(RecoveryTarget::NewProject),
            Some(2) => return Ok(RecoveryTarget::Original),
            _ => {}
        }
    } else {
        body.push_str("\nThe replacement at the previous path will not be trusted.");
        if choose(RECOVERY_HEADING, &body, "Reconnect the original project here")? {
            return Ok(RecoveryTarget::Original);
        }
    }
    bail!("Project recovery cancelled; project bindings were not changed.")
}

/// Asks before an interactive session starts in a folder not trusted yet,
/// and before the first start in bypass mode. Declining exits.
pub fn confirm(data_dir: &Path, folder: &Path, bypass: bool, full_access: bool) -> Result<()> {
    if !crate::terminal::picker::available() {
        return Ok(());
    }
    let folder = folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf());
    let mut answers = load(data_dir);
    // Accepting bypass mode covers the folder too: one prompt, not two.
    if !trusted(&answers, &folder) && !bypass {
        let body = format!(
            "{}\n\nQuick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source project, or work from your team). If not, take a moment to review what's in this folder first.\n\nDeepSeek Code will be able to read, edit, and execute files here.",
            deepseek_code_core::remote_project::display(&folder)
        );
        if !choose("Accessing workspace:", &body, "Yes, I trust this folder")? {
            bail!("Folder not trusted; nothing was changed.");
        }
        answers.trusted_folders.push(folder.clone());
        save(data_dir, &answers)?;
    }
    if full_access && !answers.full_access_accepted {
        let body = "In Full Access mode, DeepSeek Code runs every command without asking, ignores your deny rules and runs commands outside the sandbox, with full network and file access.\n\nUse it only on a disposable machine or container that you can restore.\n\nBy proceeding, you accept all responsibility for actions taken while running in Full Access mode.";
        if !choose("WARNING: DeepSeek Code running in Full Access mode", body, "Yes, I accept")? {
            bail!("Full Access mode not accepted.");
        }
        answers.full_access_accepted = true;
        answers.bypass_accepted = true;
        save(data_dir, &answers)?;
    }
    if bypass && !answers.bypass_accepted {
        let body = "In Bypass Permissions mode, DeepSeek Code will not ask for your approval before running potentially dangerous commands. Explicit deny rules still apply.\n\nThis mode should only be used in a sandboxed container or VM that has restricted internet access and can easily be restored if damaged.\n\nBy proceeding, you accept all responsibility for actions taken while running in Bypass Permissions mode.";
        if !choose("WARNING: DeepSeek Code running in Bypass Permissions mode", body, "Yes, I accept")? {
            bail!("Bypass Permissions mode not accepted.");
        }
        answers.bypass_accepted = true;
        save(data_dir, &answers)?;
    }
    if bypass && !trusted(&answers, &folder) {
        answers.trusted_folders.push(folder);
        save(data_dir, &answers)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_covers_subfolders_and_answers_persist() {
        let dir = tempfile::tempdir().unwrap();
        let mut answers = load(dir.path());
        assert!(!trusted(&answers, Path::new("/work/app")));
        answers.trusted_folders.push("/work".into());
        answers.bypass_accepted = true;
        save(dir.path(), &answers).unwrap();
        let reloaded = load(dir.path());
        assert!(trusted(&reloaded, Path::new("/work/app/src")));
        assert!(!trusted(&reloaded, Path::new("/other")));
        assert!(reloaded.bypass_accepted);
    }
}
