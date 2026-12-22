//! Edit one saved binding, never the session's filtered/merged list of roots.
use super::SessionDb;
use crate::db::project_repo::{self, ProjectRow};
use crate::services::{session_trust, session_workspace};
use anyhow::{ensure, Context, Result};
use rusqlite::params;
use std::path::Path;

pub struct ProjectDirectories {
    pub project: ProjectRow,
    pub excluded: Vec<String>,
    pub session: Vec<String>,
}

#[derive(Clone, Copy)]
pub enum DirectoryEdit {
    TrustProject,
    AddSession,
    RemoveProject,
    RemoveSession,
}

impl SessionDb {
    pub fn project_directories(&self) -> Result<ProjectDirectories> {
        self.repository().directory_snapshot(|c, id| {
            let project = session_trust::base_project(c, id)?;
            let mut stmt = c.prepare("SELECT path FROM deepseek_code_conversation_folders WHERE conversation_id=?1 AND project_id=?2 ORDER BY rowid")?;
            let session = stmt.query_map(params![id, project.id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(ProjectDirectories {
                project,
                session,
                excluded: session_trust::exclusions(c, id)?,
            })
        })
    }

    /// Additions require the canonical path the user confirmed. Removals use
    /// the literal stored path, even when it no longer resolves on this host.
    pub fn edit_directory(
        &self,
        expected: &ProjectRow,
        edit: DirectoryEdit,
        path: &str,
    ) -> Result<()> {
        let _guards = self.repository().update_workspace("edit directory binding", |tx, id| {
            let saved = session_trust::base_project(tx, id)?;
            ensure!(saved.id == expected.id && saved.folders == expected.folders,
                "Project directories changed; refresh before editing");
            project_repo::verify_primary(tx, &saved)?;
            let primary = saved.workspace_path.as_deref().context("No primary directory")?;
            ensure!(path != primary && saved.folders.first().is_some_and(|f| f.path == primary),
                "Cannot edit the primary directory");
            let mut guards = Default::default();
            if matches!(edit, DirectoryEdit::AddSession | DirectoryEdit::TrustProject) {
                ensure!(project_repo::normalize_folders(&[path.to_owned()])?[0] == path,
                    "Directory changed since confirmation");
                ensure!(!saved.folders.iter().any(|f| f.path == path), "Already a project directory");
            }
            match edit {
                DirectoryEdit::AddSession => {
                    session_workspace::change_in(tx, id, Path::new(primary), Path::new(path), true)?;
                    return Ok(guards);
                }
                DirectoryEdit::RemoveSession => {
                    ensure!(tx.execute("DELETE FROM deepseek_code_conversation_folders WHERE conversation_id=?1 AND project_id=?2 AND path=?3",
                        params![id, saved.id, path])? == 1, "Not a session directory");
                    tx.execute("UPDATE deepseek_code_conversations SET updated_at=?1 WHERE id=?2",
                        params![chrono::Utc::now().to_rfc3339(), id])?;
                    return Ok(guards);
                }
                DirectoryEdit::TrustProject => {
                    // Don't promote a session-local trust repair to project consent.
                    project_repo::require_trusted(tx, &saved.id)?;
                    let mut paths: Vec<_> = saved.folders.iter().map(|f| f.path.clone()).collect();
                    paths.push(path.to_owned());
                    project_repo::set_folders(tx, &saved.id, &paths)?;
                    project_repo::trust_folders(tx, &saved.id, &[path.to_owned()])?;
                    let checked = project_repo::require_trusted(tx, &saved.id)?;
                    ensure!(checked.folders.iter().map(|f| &f.path).eq(&paths), "Directory changed");
                    // Project additions affect every live workspace lease, not only this one.
                    let mut q = tx.prepare("SELECT id,incarnation FROM deepseek_code_conversations WHERE project_id=?1 AND id<>?2")?;
                    for row in q.query_map(params![saved.id, id], |r| Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?)))? {
                        let (session, incarnation) = row?;
                        self.stores.admit_workspace_change(tx, &session, &incarnation, &mut guards)?;
                    }
                }
                DirectoryEdit::RemoveProject => {
                    let mut excluded = session_trust::exclusions(tx, id)?;
                    ensure!(tx.execute("DELETE FROM deepseek_code_project_folders WHERE project_id=?1 AND path=?2 AND sort_order>0",
                        params![saved.id, path])? == 1, "Not a secondary project directory");
                    project_repo::update_project(tx, &saved.id, None, None, None, None, None)?;
                    // The DELETE trigger revokes all saved consent. Carry forward
                    // only restrictions, never approvals, for the editing session.
                    excluded.retain(|p| p != path);
                    let updated = session_trust::base_project(tx, id)?;
                    if !excluded.is_empty() {
                        session_trust::save_exclusions(tx, id, &updated, &excluded)?;
                    }
                    project_repo::validate_selection(tx, &updated, &excluded)?;
                }
            }
            tx.execute("UPDATE deepseek_code_conversations SET metadata_revision=metadata_revision+1 WHERE project_id=?1 AND id<>?2", params![saved.id, id])?;
            Ok(guards)
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{DirectoryEdit::*, *};
    use crate::db::session_store::Stores;

    #[test]
    fn project_directories_preserve_scope_and_allow_missing_bindings() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stores = Stores::open(&root.path().join("data"))?;
        let dir = |name: &str| -> Result<String> {
            let path = root.path().join(name);
            std::fs::create_dir(&path)?;
            Ok(dunce::canonicalize(path)?.to_string_lossy().into_owned())
        };
        let base = dir("main")?;
        let first = dir("missing 1")?;
        let second = dir("missing 2")?;
        let extra = dir("extra")?;
        let create = || {
            stores.create_interactive_code_session(
                Path::new(&base),
                "m",
                "p",
                &uuid::Uuid::new_v4().to_string(),
            )
        };
        let a = create()?;
        let original = a.project_directories()?.project;
        assert!(a.edit_directory(&original, RemoveProject, &base).is_err());
        a.edit_directory(&original, AddSession, &extra)?;
        a.edit_directory(&original, TrustProject, &extra)?;
        assert!(a.edit_directory(&original, RemoveProject, &extra).is_err());
        let b = create()?;
        let saved = b.project_directories()?;
        assert!(saved.session.is_empty());
        assert!(b
            .edit_directory(&saved.project, RemoveSession, &extra)
            .is_err());
        b.edit_directory(&saved.project, RemoveProject, &extra)?;
        assert_eq!(a.project_directories()?.session, [extra.as_str()]);
        a.edit_directory(&original, RemoveSession, &extra)?;
        assert!(Path::new(&extra).is_dir());
        for p in [&first, &second] {
            a.edit_directory(&a.project_directories()?.project, TrustProject, p)?;
        }
        std::fs::remove_dir(&first)?;
        std::fs::remove_dir(&second)?;
        let c = create()?;
        assert_eq!(c.project_directories()?.excluded.len(), 2);
        for p in [&first, &second] {
            c.edit_directory(&c.project_directories()?.project, RemoveProject, p)?;
            c.code_selection()?;
        }
        let fresh = create()?.project_directories()?;
        assert!(fresh.excluded.is_empty());
        assert_eq!(fresh.project.folders, original.folders);
        Ok(())
    }
}
