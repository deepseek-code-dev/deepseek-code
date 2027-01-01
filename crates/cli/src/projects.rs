//! `/projects`: move to another project's folder in a new session.
use crate::session::Session;
use crate::terminal::picker::{Entry, Picker};
use anyhow::{bail, Result};
use deepseek_code_core::{db::session_store::Projects, runtime::RuntimePaths};
use deepseek_code_im::projects::{collect, matching, Project};
use std::path::{Path, PathBuf};

fn all(session: &Session) -> Result<Vec<Project>> {
    let db = &session.store.db;
    let saved = db
        .projects()?
        .into_iter()
        .filter_map(|p| Some((PathBuf::from(p.workspace_path?), Some(p.name), None)));
    let used = db.conversations()?.into_iter().filter_map(|row| {
        let time = chrono::DateTime::parse_from_rfc3339(&row.updated_at).ok();
        Some((PathBuf::from(row.workspace_path?), None, time.map(|time| time.to_utc())))
    });
    Ok(collect(saved.chain(used)))
}

pub async fn run(argument: &str, paths: &RuntimePaths, session: &mut Session) -> Result<()> {
    let typed = Path::new(argument);
    let path = if typed.is_absolute() {
        typed.to_path_buf()
    } else {
        let mut projects = all(session)?;
        if !argument.is_empty() {
            projects = matching(&projects, argument);
        }
        match projects.as_slice() {
            [] if argument.is_empty() => bail!("No projects yet. Use /projects PATH."),
            [] => bail!("No project matches \"{argument}\". Use /projects to see all of them, or /projects PATH."),
            [project] if !argument.is_empty() => project.path.clone(),
            _ if !crate::terminal::picker::available() => {
                for project in &projects {
                    command_println!("{}\t{}", project.title, project.path.display());
                }
                command_eprintln!("Use /projects NAME or /projects PATH to switch.");
                return Ok(());
            }
            _ => {
                let here = session.workspace.canonicalize().ok();
                let entries: Vec<_> = projects
                    .iter()
                    .map(|project| {
                        let mut detail = project.path.display().to_string();
                        if let Some(used) = project.used {
                            detail.push_str(&format!(
                                " · {}",
                                crate::extended_commands::ago(&used.to_rfc3339())
                            ));
                        }
                        if here.as_ref() == Some(&project.path) {
                            detail.push_str(" · current");
                        }
                        Entry { title: project.title.clone(), detail }
                    })
                    .collect();
                let picker = Picker {
                    heading: "Switch project",
                    subtitle: Some("Starts a new session in that folder; /resume continues an earlier one"),
                    entries: &entries,
                    search: true,
                    hint: "Type to search · Enter to switch · Esc to cancel",
                    selected: 0,
                };
                let Some(index) = picker.run()? else { return Ok(()) };
                projects[index].path.clone()
            }
        }
    };
    let path = deepseek_code_im::router::validate_workspace_path(&path)?;
    if session.workspace.canonicalize().is_ok_and(|here| here == path) {
        command_eprintln!("Already in {}", path.display());
        return Ok(());
    }
    // A session without messages moves; one with messages stays where it is.
    if !session.store.history(&session.id)?.is_empty() {
        let previous = session.id.clone();
        session.clear().await?;
        command_eprintln!("New session: {}. Previous history retained: {previous}", session.id);
    }
    let path = path.display().to_string();
    Box::pin(crate::session_commands::handle("/cd", &path, paths, session)).await?;
    crate::handoff::startup(session, false, true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[tokio::test]
    async fn switching_keeps_a_used_session_and_moves_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folders = ["first", "second", "third"].map(|name| root.join(name));
        for folder in &folders {
            std::fs::create_dir(folder).unwrap();
        }
        let paths = RuntimePaths::new(root.join("data")).unwrap();
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        let provider = serde_json::from_value(serde_json::json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1/v1","api_key":"fixture-only","api_format":"openai","enabled":true,"models":[{"id":"fixture-model","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]})).unwrap();
        let selection = crate::config::Selection {
            providers: vec![provider],
            provider_id: "fixture".into(),
            model: "fixture-model".into(),
        };
        let cli = crate::args::Cli::parse_from(["dcl", "--print"]);
        let store = deepseek_code_core::runtime::SessionStore::new(paths.open_database().unwrap());
        let first = store.create(&folders[0], "fixture-model", "fixture").unwrap();
        store.append(&first, "user", "Keep this").unwrap();
        let mut session = Session::open(&cli, &paths, selection, Some(&first)).await.unwrap();

        // The folder in use and one that does not exist change nothing.
        let missing = root.join("missing");
        run(folders[0].to_str().unwrap(), &paths, &mut session).await.unwrap();
        assert!(run(missing.to_str().unwrap(), &paths, &mut session).await.is_err());
        assert!(run("no such project", &paths, &mut session).await.is_err());
        assert_eq!(session.id, first);

        run(folders[1].to_str().unwrap(), &paths, &mut session).await.unwrap();
        let second = session.id.clone();
        assert_ne!(second, first);
        assert_eq!(session.workspace, folders[1]);
        run(folders[2].to_str().unwrap(), &paths, &mut session).await.unwrap();
        assert_eq!(session.id, second);
        assert_eq!(session.workspace, folders[2]);

        session.resume_saved(&paths, &first).await.unwrap();
        assert_eq!(session.workspace, folders[0]);
        assert_eq!(session.store.history(&first).unwrap().len(), 1);
    }
}
