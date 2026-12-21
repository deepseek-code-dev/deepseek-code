//! Session-local workspace changes using the same project trust model as Desktop.
use crate::{
    db::{project_repo, session_store::SessionAccess},
    native_engine::workspace,
};
use anyhow::{ensure, Context, Result};
use std::path::{Path, PathBuf};

/// Read the saved scope even when a root is missing. Project trust takes
/// precedence if a later project edit also includes an explicitly added path.
pub(crate) fn with_added(
    conn: &rusqlite::Connection,
    id: &str,
    mut project: project_repo::ProjectRow,
) -> Result<project_repo::ProjectRow> {
    super::session_trust::apply_consent(conn, id, &mut project)?;
    let mut stmt = conn.prepare_cached(
        "SELECT path FROM deepseek_code_conversation_folders
         WHERE conversation_id=?1 AND project_id=?2 ORDER BY rowid",
    )?;
    for path in stmt.query_map([id, &project.id], |r| r.get::<_, String>(0))? {
        let path = path?;
        if !project.folders.iter().any(|f| f.path == path) {
            project.folders.push(project_repo::ProjectFolder {
                path,
                trusted: true,
            });
        }
    }
    Ok(project)
}

pub fn change(
    db: &impl SessionAccess,
    id: &str,
    base: &Path,
    argument: &str,
    add: bool,
) -> Result<PathBuf> {
    let raw = argument.trim().trim_matches('"');
    ensure!(!raw.is_empty(), "A directory is required");
    let path = Path::new(raw);
    let target = std::fs::canonicalize(if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    })
    .context("Directory is unavailable")?;
    ensure!(target.is_dir(), "Path must be a directory");
    db.select_session(id)?
        .change_workspace(base, &target, add)
        .context("Changing session workspace")
}

pub(crate) fn change_in(
    tx: &rusqlite::Connection,
    id: &str,
    _base: &Path,
    target: &Path,
    add: bool,
) -> Result<PathBuf> {
    if !add {
        crate::native_engine::workspace::rebind_in(tx, id, target)?;
        return Ok(target.to_owned());
    }
    let path = project_repo::normalize_folders(&[target.to_str().context("Invalid workspace path")?.to_owned()])?.remove(0);
    add_selected_in(tx, id, &path)
}

fn add_selected_in(tx: &rusqlite::Connection, id: &str, path: &str) -> Result<PathBuf> {
    let original = workspace::conversation_project(tx, id)?.context("Session has no project")?;
    let source = original
        .workspace_path
        .as_deref()
        .context("Project has no working directory")?;
    workspace::validate_source(Path::new(source))?;
    let cwd = workspace::resolve_workspace(tx, Path::new(source), id, None)?.0;
    if Path::new(path) != cwd && !original.folders.iter().any(|f| f.path == path) {
        tx.execute(
            "INSERT INTO deepseek_code_conversation_folders(conversation_id,project_id,path) VALUES(?1,?2,?3)",
            rusqlite::params![id, original.id, path],
        )?;
        tx.execute(
            "UPDATE deepseek_code_conversations SET updated_at=?1 WHERE id=?2",
            rusqlite::params![chrono::Utc::now().to_rfc3339(), id],
        )?;
    }
    Ok(cwd)
}

/// Adds the folders of `parent` after its main one. A folder that is gone is
/// left out: it must not stop the child from starting.
pub(crate) fn inherit_in(
    tx: &rusqlite::Connection,
    parent: &str,
    id: &str,
    _base: &Path,
) -> Result<()> {
    // Read as stored: the checked lookup refuses the whole list when one folder
    // is gone, so each folder is checked here instead.
    let project = crate::db::conversation_repo::conversation_metadata(tx, parent)?
        .and_then(|session| session.project_id);
    let Some(project) = project
        .map(|project| project_repo::get_project(tx, &project))
        .transpose()?
        .flatten()
    else {
        return Ok(());
    };
    let project = with_added(tx, parent, project)?;
    for folder in project.folders.iter().skip(1) {
        // Only the folder that was trusted, not one a link now leads to.
        if folder.trusted
            && project_repo::normalize_folders(std::slice::from_ref(&folder.path))
                .is_ok_and(|current| current[0] == folder.path)
        {
            add_selected_in(tx, id, &folder.path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DbManager;
    use crate::runtime::SessionStore;
    use std::sync::Arc;

    #[test]
    fn changes_are_isolated_persistent_and_validate_directories() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let store = SessionStore::new(Arc::new(
            DbManager::new(root.path().join("db.sqlite")).unwrap(),
        ));
        store.db.init().unwrap();
        let a = store.create(&first, "model", "provider").unwrap();
        let b = store.create(&first, "model", "provider").unwrap();
        let before = crate::services::session_trust::inspect(&store.db, &a).unwrap();
        change(&store.db, &a, &first, second.to_str().unwrap(), true).unwrap();
        change(&store.db, &a, &first, "../second/.", true).unwrap();
        change(&store.db, &a, &first, ".", true).unwrap();
        store
            .db
            .with_conn(|conn| {
                let scope = workspace::conversation_project(conn, &a).unwrap().unwrap();
                assert_eq!(scope.id, before.id);
                assert_eq!(scope.folders.len(), 2);
                assert!(scope.folders[1].trusted);
                let saved = project_repo::get_project(conn, &before.id)
                    .unwrap()
                    .unwrap();
                assert_eq!(saved.folders.len(), 1);
                assert_eq!(saved.updated_at, before.updated_at);
                assert_eq!(
                    workspace::conversation_project(conn, &b)
                        .unwrap()
                        .unwrap()
                        .folders
                        .len(),
                    1
                );
            })
            .unwrap();
        assert!(change(&store.db, &a, &first, "absent", false).is_err());
        let result = change(&store.db, &a, &first, second.to_str().unwrap(), false).unwrap();
        assert_eq!(
            std::fs::canonicalize(&result).unwrap(),
            std::fs::canonicalize(second).unwrap()
        );
        assert_eq!(store.workspace(&a, root.path()).unwrap(), result);
        assert_eq!(
            std::fs::canonicalize(store.workspace(&b, root.path()).unwrap()).unwrap(),
            std::fs::canonicalize(first).unwrap()
        );
    }

    #[test]
    fn new_session_does_not_inherit_added_folders() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let store = SessionStore::new(Arc::new(
            DbManager::new(root.path().join("db.sqlite")).unwrap(),
        ));
        store.db.init().unwrap();
        let a = store.create(&first, "model", "provider").unwrap();
        change(&store.db, &a, &first, second.to_str().unwrap(), true).unwrap();
        std::fs::remove_dir(&second).unwrap();
        let c = store.create(&first, "model", "provider").unwrap();
        store
            .db
            .with_conn(|conn| {
                assert_eq!(
                    workspace::conversation_project(conn, &c)
                        .unwrap()
                        .unwrap()
                        .folders
                        .len(),
                    1
                );
            })
            .unwrap();
        let third = root.path().join("third");
        std::fs::create_dir(&third).unwrap();
        change(&store.db, &c, &first, third.to_str().unwrap(), true).unwrap();
    }

    #[test]
    fn change_waits_for_another_writer_instead_of_failing() {
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let path = root.path().join("db.sqlite");
        let store = SessionStore::new(Arc::new(DbManager::new(path.clone()).unwrap()));
        store.db.init().unwrap();
        let a = store.create(&first, "model", "provider").unwrap();
        let (holder, release) = crate::db::test_support::hold_write_lock(path);
        let releaser =
            crate::db::test_support::release_after(release, holder, Duration::from_secs(6));
        let started = Instant::now();
        let result = change(&store.db, &a, &first, second.to_str().unwrap(), false).unwrap();
        assert!(
            started.elapsed() >= Duration::from_secs(5),
            "change returned after {:?}",
            started.elapsed()
        );
        releaser.join().unwrap();
        assert_eq!(
            std::fs::canonicalize(result).unwrap(),
            std::fs::canonicalize(second).unwrap()
        );
    }
}
