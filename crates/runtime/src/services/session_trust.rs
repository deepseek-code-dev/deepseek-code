//! Explicit, session-local repair of saved project trust.
use crate::{
    db::{conversation_repo, project_repo, session_store::SessionAccess},
    native_engine::workspace,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(crate) fn project(conn: &Connection, id: &str) -> Result<project_repo::ProjectRow> {
    super::session_workspace::with_added(conn, id, base_project(conn, id)?)
}

// Keep approvals as the original JSON array. A restriction is deliberately
// not an approval: older readers fail closed instead of granting extra roots.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Scope {
    Approved(Vec<String>),
    Restricted { excluded: Vec<String> },
}

pub(crate) fn save_exclusions(
    conn: &Connection,
    id: &str,
    project: &project_repo::ProjectRow,
    excluded: &[String],
) -> Result<()> {
    let scope = Scope::Restricted {
        excluded: excluded.to_vec(),
    };
    conn.execute(
        "INSERT INTO deepseek_code_conversation_trust(conversation_id,project_id,saved_folders,approved_paths) VALUES(?1,?2,?3,?4)",
        params![id, project.id, serde_json::to_string(&project.folders)?, serde_json::to_string(&scope)?],
    )?;
    Ok(())
}

fn snapshot(conn: &Connection, id: &str) -> Result<Option<(String, String, Scope)>> {
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT project_id,saved_folders,approved_paths FROM deepseek_code_conversation_trust WHERE conversation_id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    row.map(|(project, saved, scope)| Ok((project, saved, serde_json::from_str(&scope)?)))
        .transpose()
}

pub(crate) fn exclusions(conn: &Connection, id: &str) -> Result<Vec<String>> {
    if let Some((project_id, saved, Scope::Restricted { excluded })) = snapshot(conn, id)? {
        let project = project_repo::get_project(conn, &project_id)?.context("Project not found")?;
        if saved == serde_json::to_string(&project.folders)? {
            return Ok(excluded);
        }
    }
    Ok(Vec::new())
}

/// A repair is local consent for this exact snapshot, not a second project
/// with another memory directory. Project edits revoke the saved decision.
pub(crate) fn apply_consent(
    conn: &Connection,
    id: &str,
    project: &mut project_repo::ProjectRow,
) -> Result<()> {
    let Some((project_id, saved, scope)) = snapshot(conn, id)? else {
        return Ok(());
    };
    if project_id != project.id || saved != serde_json::to_string(&project.folders)? {
        return Ok(());
    }
    match scope {
        Scope::Restricted { excluded } => {
            project_repo::restrict_folders(&mut project.folders, &excluded)?
        }
        Scope::Approved(approved) => {
            ensure!(
                approved.len() == project.folders.len(),
                "Invalid session trust snapshot"
            );
            for (folder, path) in project.folders.iter_mut().zip(approved) {
                if folder.path != path {
                    ensure!(
                        project_repo::normalize_folders(std::slice::from_ref(&folder.path))?[0]
                            == path,
                        "Project folder changed since approval"
                    );
                    folder.path = path;
                }
                folder.trusted = true;
            }
        }
    }
    Ok(())
}

pub(crate) fn base_project(conn: &Connection, id: &str) -> Result<project_repo::ProjectRow> {
    let session =
        conversation_repo::conversation_metadata(conn, id)?.context("Session not found")?;
    ensure!(
        session.workspace_mode == "code",
        "Only Code sessions can be trusted in CLI"
    );
    ensure!(!session.archived, "Session is archived");
    let project = project_repo::get_project(
        conn,
        session
            .project_id
            .as_deref()
            .context("Session has no project")?,
    )?
    .context("Project not found")?;
    ensure!(!project.is_archived, "Project is archived");
    Ok(project)
}

/// Unlike resume, inspection must remain usable when trust is invalid.
pub fn inspect(db: &impl SessionAccess, id: &str) -> Result<project_repo::ProjectRow> {
    db.select_session(id)?.inspect_project_trust()
}

#[derive(Debug, Serialize)]
pub struct Repaired {
    pub session_id: String,
    pub project_id: String,
    pub folders: Vec<String>,
    pub workspace: PathBuf,
}

/// Every existing project root must be explicitly selected. This is not a
/// relocation command: missing source folders and unrelated roots are rejected.
pub fn repair(
    db: &impl SessionAccess,
    data_root: &Path,
    id: &str,
    folders: &[PathBuf],
) -> Result<Repaired> {
    let owner = db.select_session(id)?;
    let requested = project_repo::normalize_folders(
        &folders
            .iter()
            .map(|p| {
                p.to_str()
                    .map(str::to_owned)
                    .context("Invalid workspace path")
            })
            .collect::<Result<Vec<_>>>()?,
    )?;
    // The same exclusive claim used by the worker prevents a concurrent launch.
    // Idle persistent workers also own this claim and must be shut down first.
    let _claim = super::background_sessions::SessionClaim::acquire(data_root, id, &uuid::Uuid::new_v4().to_string())
        .context("Cannot repair trust while a session worker owns this session; stop its tasks and shut down the worker first")?;
    ensure!(
        !super::background_sessions::possible_executions(data_root, id)?
            .iter()
            .any(|job| job.session_id == id
                && matches!(job.status.as_str(), "starting" | "running" | "unresponsive")),
        "Cannot repair trust while this session has an active task; stop it first"
    );
    owner.repair_project_trust(data_root, &requested)
}

pub(crate) fn repair_in(
    tx: &Connection,
    data_root: &Path,
    id: &str,
    requested: &[String],
) -> Result<Repaired> {
    let base = base_project(tx, id)?;
    let excluded = exclusions(tx, id)?;
    let base_count = base
        .folders
        .len()
        .checked_sub(excluded.len())
        .context("Invalid session folder exclusions")?;
    let saved_folders = serde_json::to_string(&base.folders)?;
    let original = super::session_workspace::with_added(tx, id, base)?;
    let original_paths = original
        .folders
        .iter()
        .map(|f| f.path.clone())
        .collect::<Vec<_>>();
    let expected = project_repo::normalize_folders(&original_paths).context(
        "A saved project folder is unavailable; restore that folder before repairing trust",
    )?;
    ensure!(requested.len() == expected.len() && requested.iter().all(|p| expected.contains(p)),
            "Supply every current project folder with --folder; missing or unrelated folders are not accepted. Expected: {}", expected.join("; "));
    let source = original
        .workspace_path
        .as_deref()
        .context("Project has no working directory")?;
    let normalized_source = project_repo::normalize_folders(&[source.to_owned()])?.remove(0);
    let readable_source = source
        .strip_prefix("\\\\?\\UNC\\")
        .map(|p| format!("\\\\{p}"))
        .unwrap_or_else(|| source.strip_prefix("\\\\?\\").unwrap_or(source).to_owned());
    let saved_source = Path::new(&readable_source).components().collect::<Vec<_>>();
    let current_source = Path::new(&normalized_source)
        .components()
        .collect::<Vec<_>>();
    ensure!(saved_source.len() == current_source.len() && saved_source.iter().zip(&current_source).all(|(a,b)| {
            if cfg!(windows) { a.as_os_str().to_string_lossy().eq_ignore_ascii_case(&b.as_os_str().to_string_lossy()) } else { a == b }
        }), "Project source folder changed; restore its original identity or start a new session in the new folder");
    ensure!(
        expected.first() == Some(&normalized_source),
        "Project source is not its primary folder; restore its source identity first"
    );
    let mismatched_mapping: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM deepseek_code_conversation_worktrees WHERE conversation_id=?1 AND project_id<>?2)", params![id, original.id], |row| row.get(0))?;
    ensure!(!mismatched_mapping, "Session worktree project identity changed; restore its original mapping before repairing trust");
    // Never replace the original source with a managed worktree path.
    let managed = crate::worktree::session::resolve(tx, id, &original.id, Path::new(source))?;
    let base_paths = &original_paths[..base_count];
    let normalized_base = project_repo::normalize_folders(base_paths)?;
    ensure!(
        normalized_base.len() == base_count && expected.starts_with(&normalized_base),
        "Project folders changed during repair"
    );
    let project_id = original.id;
    if normalized_base != base_paths || original.folders[..base_count].iter().any(|f| !f.trusted) {
        ensure!(
            excluded.is_empty(),
            "Update the project folders before repairing this session"
        );
        tx.execute(
            "INSERT OR REPLACE INTO deepseek_code_conversation_trust(conversation_id,project_id,saved_folders,approved_paths) VALUES(?1,?2,?3,?4)",
            params![id, project_id, saved_folders, serde_json::to_string(&normalized_base)?],
        )?;
    }
    let added = &expected[normalized_base.len()..];
    if added != &original_paths[base_count..] {
        tx.execute(
            "DELETE FROM deepseek_code_conversation_folders WHERE conversation_id=?1",
            [id],
        )?;
        for path in added {
            tx.execute(
                "INSERT INTO deepseek_code_conversation_folders(conversation_id,project_id,path) VALUES(?1,?2,?3)",
                params![id, project_id, path],
            )?;
        }
    }
    let (resolved, _) =
        workspace::resolve_workspace(tx, &data_root.join("data/workspaces"), id, None)?;
    if let Some(managed) = managed {
        ensure!(
            resolved == managed,
            "Trust repair changed the managed workspace"
        );
    }
    tx.execute(
        "UPDATE deepseek_code_conversations SET workspace_path=?1 WHERE id=?2",
        params![resolved.to_string_lossy(), id],
    )?;
    Ok(Repaired {
        session_id: id.into(),
        project_id,
        folders: expected,
        workspace: resolved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{RuntimePaths, SessionStore};

    fn fixture() -> (
        tempfile::TempDir,
        RuntimePaths,
        SessionStore,
        String,
        PathBuf,
    ) {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("中文 source");
        std::fs::create_dir(&source).unwrap();
        let paths = RuntimePaths::new(root.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(&source, "model", "provider").unwrap();
        (root, paths, store, id, source)
    }
    fn distrust(store: &SessionStore, id: &str) {
        let project = inspect(&store.db, id).unwrap();
        store
            .db
            .fixture_directory(|conn| {
                conn.execute(
                    "UPDATE deepseek_code_project_folders SET trusted=0 WHERE project_id=?1",
                    [&project.id],
                )
            })
            .unwrap()
            .unwrap();
    }

    #[test]
    fn trust_repair_keeps_added_folders_local_and_preserves_project_identity() -> Result<()> {
        let (root, paths, store, id, source) = fixture();
        let other = store.create(&source, "model", "provider")?;
        let original = inspect(&store.db, &id)?;
        let added = root.path().join("added");
        std::fs::create_dir(&added)?;
        crate::services::session_workspace::change(
            &store.db,
            &id,
            &source,
            added.to_str().unwrap(),
            true,
        )?;
        let roots = [source, added];
        assert!(repair(&store.db, &paths.data_dir, &id, &roots[..1]).is_err());
        let healthy = repair(&store.db, &paths.data_dir, &id, &roots)?;
        assert_eq!(healthy.project_id, original.id);
        distrust(&store, &id);
        let repaired = repair(&store.db, &paths.data_dir, &id, &roots)?;
        assert_eq!(repaired.project_id, original.id);
        assert_eq!(repaired.folders, healthy.folders);
        assert_eq!(inspect(&store.db, &id)?.folders.len(), 2);
        assert_eq!(inspect(&store.db, &other)?.folders.len(), 1);
        assert!(store.resume(&other).is_err());
        let saved = store
            .db
            .fixture_directory(|conn| project_repo::get_project(conn, &repaired.project_id))??
            .unwrap();
        assert_eq!(saved.folders.len(), 1);
        assert!(!saved.folders[0].trusted);
        store.resume(&id)?;
        distrust(&store, &id);
        assert!(
            store.resume(&id).is_err(),
            "edited trust must revoke local consent"
        );
        Ok(())
    }

    #[test]
    fn complete_explicit_roots_repair_only_selected_session_and_preserve_history() {
        let (root, paths, store, id, source) = fixture();
        let second = root.path().join("second root");
        std::fs::create_dir(&second).unwrap();
        let other = store.create(&source, "model", "provider").unwrap();
        let original = inspect(&store.db, &id).unwrap();
        store
            .db
            .fixture_directory(|conn| {
                project_repo::set_folders(
                    conn,
                    &original.id,
                    &[
                        source.to_string_lossy().into_owned(),
                        second.to_string_lossy().into_owned(),
                    ],
                )
                .unwrap();
                project_repo::insert_project_file(
                    conn,
                    "attachment",
                    &original.id,
                    Some("notes"),
                    Some("notes.txt"),
                    Some(20),
                    Some("text/plain"),
                )
                .unwrap();
            })
            .unwrap();
        store.append(&id, "user", "keep transcript").unwrap();
        distrust(&store, &id);
        assert!(store.resume(&id).is_err());
        assert!(repair(&store.db, &paths.data_dir, &id, &[source.clone()]).is_err());
        assert!(repair(
            &store.db,
            &paths.data_dir,
            &id,
            &[source.clone(), second.clone(), root.path().to_owned()]
        )
        .is_err());
        assert_eq!(inspect(&store.db, &id).unwrap().id, original.id);
        let fixed = repair(&store.db, &paths.data_dir, &id, &[second, source.clone()]).unwrap();
        assert_eq!(fixed.project_id, original.id);
        assert!(store.resume(&id).is_ok());
        assert_eq!(
            std::fs::canonicalize(fixed.workspace).unwrap(),
            source.canonicalize().unwrap()
        );
        assert_eq!(store.history(&id).unwrap()[0]["content"], "keep transcript");
        assert_eq!(inspect(&store.db, &other).unwrap().id, original.id);
        assert!(store.resume(&other).is_err());
        store
            .db
            .fixture_directory(|conn| {
                assert_eq!(
                    project_repo::list_project_files(conn, &fixed.project_id)
                        .unwrap()
                        .len(),
                    1
                );
            })
            .unwrap();
    }

    #[test]
    fn unavailable_roots_and_source_identity_drift_are_rejected_without_mutation() {
        let (root, paths, store, id, source) = fixture();
        distrust(&store, &id);
        let original = inspect(&store.db, &id).unwrap();
        let moved = root.path().join("moved");
        std::fs::rename(&source, &moved).unwrap();
        assert!(repair(&store.db, &paths.data_dir, &id, &[moved.clone()]).is_err());
        std::fs::rename(&moved, &source).unwrap();
        // A path that now resolves through a different parent cannot redefine
        // the saved source identity, even when explicitly supplied.
        let ambiguous = source.join("..").join(source.file_name().unwrap());
        store
            .db
            .fixture_directory(|conn| {
                conn.execute(
                    "UPDATE deepseek_code_projects SET workspace_path=?1 WHERE id=?2",
                    params![ambiguous.to_string_lossy(), original.id],
                )
            })
            .unwrap()
            .unwrap();
        let error = repair(&store.db, &paths.data_dir, &id, &[source]).unwrap_err();
        assert!(format!("{error:#}").contains("source folder changed"));
        assert_eq!(inspect(&store.db, &id).unwrap().id, original.id);
        assert!(!paths.layout().turn_claim(&id).exists());
    }

    #[test]
    fn worker_claim_blocks_repair_and_is_never_removed() {
        let (_root, paths, store, id, source) = fixture();
        distrust(&store, &id);
        let owner = super::super::background_sessions::SessionClaim::acquire(
            &paths.data_dir,
            &id,
            "worker-owner",
        )
        .unwrap();
        let error = repair(&store.db, &paths.data_dir, &id, &[source]).unwrap_err();
        assert!(error.to_string().contains("worker owns"));
        assert_eq!(
            std::fs::read_to_string(paths.layout().turn_claim(&id)).unwrap(),
            "worker-owner"
        );
        drop(owner);
    }

    #[test]
    fn changed_secondary_path_requires_full_explicit_selection() {
        let (root, paths, store, id, source) = fixture();
        let second = root.path().join("secondary");
        std::fs::create_dir(&second).unwrap();
        let original = inspect(&store.db, &id).unwrap();
        store
            .db
            .fixture_directory(|conn| {
                project_repo::set_folders(
                    conn,
                    &original.id,
                    &[
                        source.to_string_lossy().into_owned(),
                        second.to_string_lossy().into_owned(),
                    ],
                )
                .unwrap();
                conn.execute(
                    "UPDATE deepseek_code_project_folders SET path=?1 WHERE project_id=?2 AND sort_order=1",
                    params![
                        second.join("..").join("secondary").to_string_lossy(),
                        original.id
                    ],
                )
                .unwrap();
            })
            .unwrap();
        assert!(store.resume(&id).is_err());
        repair(&store.db, &paths.data_dir, &id, &[source, second]).unwrap();
        assert!(store.resume(&id).is_ok());
    }

    #[test]
    fn managed_worktree_and_fork_keep_original_source_mapping() {
        let (_root, paths, store, id, source) = fixture();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&source)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.email", "fixture@example.com"]);
        git(&["config", "user.name", "Fixture"]);
        git(&["commit", "--allow-empty", "-m", "initial"]);
        let prepared =
            crate::worktree::session::prepare_named(&source, Some("trust-test")).unwrap();
        let original = inspect(&store.db, &id).unwrap();
        store
            .db
            .fixture_directory(|conn| {
                prepared.save(conn, &id, &original.id, source.to_str().unwrap())
            })
            .unwrap()
            .unwrap();
        let fork = store.fork(&id).unwrap();
        distrust(&store, &id);
        let fixed = repair(&store.db, &paths.data_dir, &fork, &[source.clone()]).unwrap();
        assert_eq!(fixed.workspace, prepared.path);
        assert_eq!(
            store
                .workspace(&fork, &paths.data_dir.join("data/workspaces"))
                .unwrap(),
            prepared.path
        );
        assert!(store.resume(&id).is_err());
        store
            .db
            .fixture_directory(|conn| {
                let source_saved: String = conn
                    .query_row(
                        "SELECT source_path FROM deepseek_code_conversation_worktrees WHERE conversation_id=?1",
                        [&fork],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    Path::new(&source_saved).canonicalize().unwrap(),
                    source.canonicalize().unwrap()
                );
            })
            .unwrap();
        prepared.cleanup();
    }
}
