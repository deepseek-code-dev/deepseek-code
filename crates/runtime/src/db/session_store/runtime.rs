//! Resolve the same project and history for interactive hosts, SDKs and workers.
use super::{lifecycle::Launch, CreateOptions, ProjectSelection, SessionDb, SessionWrite, Stores};
use crate::db::{conversation_repo::ConversationRow, project_repo};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

impl Stores {
    pub fn create_code_session(
        &self,
        workspace: &Path,
        model: &str,
        provider: &str,
        id: &str,
    ) -> Result<SessionDb> {
        self.create_code(workspace, model, provider, id, Launch::Strict)
    }

    pub(crate) fn create_child_code_session(
        &self,
        workspace: &Path,
        model: &str,
        provider: &str,
        id: &str,
        parent: &str,
    ) -> Result<SessionDb> {
        self.create_code(workspace, model, provider, id, Launch::Child(parent))
    }

    /// Only a new interactive session may omit missing, saved secondary roots.
    /// Explicit launch directories and executing resumes stay strict.
    pub fn create_interactive_code_session(
        &self,
        workspace: &Path,
        model: &str,
        provider: &str,
        id: &str,
    ) -> Result<SessionDb> {
        self.create_code(workspace, model, provider, id, Launch::Interactive)
    }

    /// Only the foreground terminal can authorize a move onto a reused path.
    /// Ask after releasing the failed create's transaction and session locks.
    pub fn create_interactive_code_session_with_recovery(
        &self,
        workspace: &Path,
        model: &str,
        provider: &str,
        id: &str,
        confirm: impl FnOnce(&project_repo::WorkspaceRecovery) -> Result<project_repo::RecoveryTarget>,
    ) -> Result<SessionDb> {
        let error = match self.create_interactive_code_session(workspace, model, provider, id) {
            Ok(session) => return Ok(session),
            Err(error) => error,
        };
        let Some(conflict) = error.downcast_ref::<project_repo::WorkspaceConflict>() else {
            return Err(error);
        };
        let preview = self.global().read(|c| {
            project_repo::WorkspaceRecovery::preview(c, conflict, workspace)
        })?;
        let Some(plan) = preview else { return Err(error) };
        let target = confirm(&plan)?;
        let destination = plan.target_path(target)?;
        // create_code admits the destination and its ancestors. A separate
        // project also needs the child locked while we reconnect the original.
        let _admission = (target == project_repo::RecoveryTarget::NewProject)
            .then(|| self.admit_workspace_path(plan.moved_path()))
            .transpose()?;
        self.create_code(
            destination,
            model,
            provider,
            id,
            Launch::Recover(&plan, target),
        )
    }

    fn create_code(
        &self,
        workspace: &Path,
        model: &str,
        provider: &str,
        id: &str,
        launch: Launch<'_>,
    ) -> Result<SessionDb> {
        let id = uuid::Uuid::parse_str(id)
            .context("Session ID must be a UUID")?
            .to_string();
        let path = workspace
            .canonicalize()
            .context("Project directory is unavailable")?;
        ensure!(path.is_dir(), "Project path must be a directory");
        let _admission = self.admit_workspace_path(&path)?;
        self.create_new(
            &id,
            CreateOptions {
                project: Some(ProjectSelection::Workspace(path)),
                workspace_mode: Some("code".into()),
                model: Some(model.into()),
                provider: Some(provider.into()),
                title: Some("CLI session".into()),
                ..Default::default()
            },
            launch,
        )
    }

    pub fn resume_code(&self, id: &str) -> Result<(SessionDb, ConversationRow)> {
        let shard = self.open_session(id)?;
        let (metadata, _) = shard.code_selection()?;
        Ok((shard, metadata))
    }

    /// Resume for a read-only history viewer.
    ///
    /// Unlike [`Self::resume_code`], a deleted project folder or managed
    /// worktree is reported as [`ResumedWorkspace::Missing`] instead of an
    /// error. Every other eligibility and trust rule stays identical.
    pub fn resume_code_for_inspection(
        &self,
        id: &str,
    ) -> Result<(SessionDb, ConversationRow, ResumedWorkspace)> {
        let shard = self.open_session(id)?;
        let (metadata, workspace) = shard.code_selection_for_inspection()?;
        Ok((shard, metadata, workspace))
    }

    pub fn latest_code(&self, workspace: &Path) -> Result<Option<ConversationRow>> {
        let workspace = workspace
            .canonicalize()
            .context("Project directory is unavailable")?;
        ensure!(workspace.is_dir(), "Project path must be a directory");
        let rows = self.global().continuation_candidates()?;
        for row in rows {
            // Worktrees and private children can have a different directory from
            // the project's main path. Only an eligible selection opens history.
            let current = self.global().read_directory_row(&row.conversation.id, |c| {
                let snapshot = c.unchecked_transaction()?;
                let matches: bool = snapshot.query_row("SELECT EXISTS(SELECT 1 FROM deepseek_code_conversations WHERE id=?1 AND incarnation=?2 AND archived=0 AND workspace_mode='code')",
                    [&row.conversation.id,&row.incarnation], |r|r.get(0))?;
                if !matches {return Ok(None);}
                let actual = super::lifecycle::workspace(&snapshot,&self.layout().workspaces(),&row.conversation.id);
                Ok(actual.ok().and_then(|p|p.canonicalize().ok()).filter(|p|p==&workspace))
            })?;
            if current.is_some() && self.open_listed(&row).is_ok() {
                return Ok(Some(row.conversation));
            }
        }
        Ok(None)
    }
}

impl SessionDb {
    /// Saved secondary roots omitted at launch, not a fresh filesystem probe.
    pub fn excluded_project_folders(&self) -> Result<Vec<String>> {
        self.repository()
            .directory_snapshot(crate::services::session_trust::exclusions)
    }

    pub fn code_selection(&self) -> Result<(ConversationRow, std::path::PathBuf)> {
        let _guard = self.stores.key_lock(&self.key, false, false)?;
        self.check_directory()?;
        self.stores.global().read(|c| {
            let tx = c.unchecked_transaction()?;
            let mut row = super::directory::one(&tx, self.id())?
                .context("Session not found")?
                .conversation;
            ensure!(
                row.workspace_mode == "code",
                "Only Code sessions can be resumed in CLI"
            );
            ensure!(!row.archived, "Session is archived");
            crate::native_engine::workspace::conversation_project(&tx, self.id())?;
            let path =
                super::lifecycle::workspace(&tx, &self.stores.layout().workspaces(), self.id())?;
            if row.project_id.is_none() {
                row.workspace_path = Some(path.to_string_lossy().into_owned());
            }
            Ok((row, path))
        })
    }

    /// The read-only counterpart of [`Self::code_selection`].
    ///
    /// A missing workspace is a display condition for inspection. Trust,
    /// archived state and canonical folder identity are still enforced exactly
    /// as they are before an executing resume.
    pub fn code_selection_for_inspection(
        &self,
    ) -> Result<(ConversationRow, ResumedWorkspace)> {
        self.inspect_with_removed_roots(&[])
    }

    /// Only an admitted turn's paused prompt may exclude an added root that
    /// has since been redirected. Never use this to authorize a workspace.
    pub(crate) fn inspect_with_removed_roots(
        &self,
        removed: &[PathBuf],
    ) -> Result<(ConversationRow, ResumedWorkspace)> {
        let _guard = self.stores.key_lock(&self.key, false, false)?;
        self.check_directory()?;
        self.stores.global().read(|c| {
            let tx = c.unchecked_transaction()?;
            let mut row = super::directory::one(&tx, self.id())?
                .context("Session not found")?
                .conversation;
            ensure!(
                row.workspace_mode == "code",
                "Only Code sessions can be resumed in CLI"
            );
            ensure!(!row.archived, "Session is archived");
            let workspace = inspection_workspace(
                &tx,
                self.id(),
                &row,
                &self.stores.layout().workspaces(),
                removed,
            )?;
            if row.project_id.is_none() {
                if let ResumedWorkspace::Available(path) = &workspace {
                    row.workspace_path = Some(path.to_string_lossy().into_owned());
                }
            }
            Ok((row, workspace))
        })
    }
}

fn inspection_workspace(
    conn: &rusqlite::Connection,
    id: &str,
    row: &ConversationRow,
    workspaces_root: &Path,
    removed: &[PathBuf],
) -> Result<ResumedWorkspace> {
    let Some(project_id) = row.project_id.as_deref().filter(|id| !id.is_empty()) else {
        let path = super::lifecycle::workspace(conn, workspaces_root, id)?;
        return Ok(ResumedWorkspace::Available(path));
    };
    let project = project_repo::get_project(conn, project_id)?.context("Project not found")?;
    ensure!(
        !project.is_archived,
        "Select an active project before sending messages"
    );
    ensure!(
        !project.folders.is_empty(),
        "Add at least one folder to this project"
    );
    let project = crate::services::session_workspace::with_added(conn, id, project)?;
    ensure!(
        project.folders.iter().all(|folder| folder.trusted),
        "Trust all project folders before starting a chat"
    );
    let mut existing = Vec::new();
    let mut missing = Vec::new();
    for (index, folder) in project.folders.iter().enumerate() {
        let path = Path::new(&folder.path);
        ensure!(
            path.is_absolute(),
            "Folder must be an existing absolute directory: {}",
            path.display()
        );
        // Keep checking trust for the entire recorded set. A replacement at
        // an excluded path is not the directory the turn was granted.
        let excluded = index > 0 && removed.iter().any(|p| p.as_os_str() == path.as_os_str());
        if !excluded && path.is_dir() {
            existing.push(folder.path.clone());
        } else {
            missing.push(folder.path.clone());
        }
    }
    if missing.is_empty() {
        // Existing folders must still match their canonical form. A relocated
        // or tampered folder never becomes readable merely because it exists.
        project_repo::validate_trusted_folders(&project.folders)?;
        project_repo::verify_primary(conn, &project)?;
        let source = project
            .workspace_path
            .as_deref()
            .context("Project has no working directory")?;
        let source_path = Path::new(source);
        ensure!(
            source_path.is_absolute() && source_path.is_dir(),
            "Project folder is unavailable"
        );
        let worktree: Option<(String, String)> = conn
            .query_row(
                "SELECT source_path,path FROM deepseek_code_conversation_worktrees WHERE conversation_id=?1 AND project_id=?2",
                params![id, project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((original, path)) = &worktree {
            let path = PathBuf::from(path);
            if path.is_absolute() && !path.is_dir() {
                let same_source = Path::new(original).canonicalize()?
                    == source_path.canonicalize()?;
                ensure!(
                    same_source,
                    "Project source folder changed; start a new conversation for this folder"
                );
                return Ok(ResumedWorkspace::Missing {
                    path: path.clone(),
                    missing_path: path,
                    reason: "Conversation worktree directory no longer exists".into(),
                });
            }
        }
        if let Some(path) =
            crate::worktree::session::resolve(conn, id, project_id, source_path)?
        {
            return Ok(ResumedWorkspace::Available(path));
        }
        let (cwd, _) = crate::native_engine::workspace::resolve_workspace(conn, workspaces_root, id, None)?;
        return Ok(ResumedWorkspace::Available(cwd));
    }
    // Other folders still on disk must be the exact canonical paths recorded
    // with their trust decision.
    if !existing.is_empty() {
        let normalized = project_repo::normalize_folders(&existing)?;
        ensure!(
            normalized == existing,
            "Project folders have changed; select and trust them again"
        );
    }
    let worktree: Option<String> = conn
        .query_row(
            "SELECT path FROM deepseek_code_conversation_worktrees WHERE conversation_id=?1 AND project_id=?2",
            params![id, project_id],
            |row| row.get(0),
        )
        .optional()?;
    let recorded = worktree
        .filter(|path| Path::new(path).is_absolute())
        .or_else(|| project.workspace_path.clone())
        .or_else(|| row.workspace_path.clone());
    let missing = missing.remove(0);
    let path = recorded
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&missing));
    let missing_path = PathBuf::from(&missing);
    // A single missing project keeps the plain directory wording. When another
    // folder is still recorded as the display workspace, name the missing
    // folder explicitly so the notice never blames the surviving folder.
    let reason = if path == missing_path {
        format!("Directory no longer exists: {}", missing_path.display())
    } else {
        format!("Project folder no longer exists: {}", missing_path.display())
    };
    Ok(ResumedWorkspace::Missing {
        path,
        missing_path,
        reason,
    })
}

/// What a resume can do with the session's saved workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumedWorkspace {
    Available(PathBuf),
    Missing {
        /// The recorded display workspace, which may still exist when another
        /// folder of a multi-folder project is gone.
        path: PathBuf,
        /// The folder or worktree path that actually disappeared.
        missing_path: PathBuf,
        reason: String,
    },
}

impl SessionWrite<'_> {
    pub(super) fn append_user_content(
        &self,
        display: &str,
        content: &Value,
        typed: bool,
    ) -> Result<String> {
        let content = crate::runtime::normalize_user_content(content)?;
        let message = self.append("user", display)?;
        self.0.execute(
            "INSERT INTO deepseek_code_message_user_content(message_id,content_json) VALUES(?1,?2)",
            params![message, serde_json::to_string(&content)?],
        )?;
        if typed {
            crate::services::permission_authority::record_conn(
                self.0,
                self.1,
                crate::services::permission_authority::Source::User,
                &content,
            )?;
        }
        Ok(message)
    }

    pub fn append_hook_user(&self, text: &str) -> Result<String> {
        let message = self.append("user", text)?;
        self.set_message_metadata(
            &message,
            &json!({"type":"hook","hookEvent":"SessionStart","promptOrigin":"hook"}),
        )?;
        Ok(message)
    }
}

#[cfg(test)]
mod inspection_tests {
    use super::*;

    struct Fixture {
        root: tempfile::TempDir,
        stores: Stores,
        project: PathBuf,
        id: String,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().join("project");
            std::fs::create_dir(&project).unwrap();
            let project = project.canonicalize().unwrap();
            let stores = Stores::open(&root.path().join("data")).unwrap();
            let id = stores
                .create_code_session(&project, "model", "provider", &uuid::Uuid::new_v4().to_string())
                .unwrap()
                .id()
                .to_owned();
            Self {
                root,
                stores,
                project,
                id,
            }
        }

        fn delete_project(&self) {
            std::fs::remove_dir_all(&self.project).unwrap();
        }

        fn missing(&self) -> ResumedWorkspace {
            self.stores
                .resume_code_for_inspection(&self.id)
                .unwrap()
                .2
        }

        fn strict_error(&self) -> String {
            format!("{:#}", self.stores.resume_code(&self.id).err().expect("strict resume"))
        }
    }

    #[test]
    fn interactive_launch_excludes_only_missing_saved_roots_across_workers_and_forks() -> Result<()> {
        use crate::db::session_store::{Branch, ProjectEdit, Projects};
        let f = Fixture::new();
        let project_id = f
            .stores
            .open_session(&f.id)?
            .code_selection()?
            .0
            .project_id
            .unwrap();
        let docs = f.root.path().join("docs");
        let extra = f.root.path().join("extra");
        std::fs::create_dir(&docs)?;
        std::fs::create_dir(&extra)?;
        let folders = [&f.project, &docs, &extra]
            .into_iter()
            .map(|p| dunce::canonicalize(p).unwrap().to_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        f.stores.edit_project(
            &project_id,
            &ProjectEdit {
                folders: Some(folders.clone()),
                ..Default::default()
            },
        )?;
        let new_id = || uuid::Uuid::new_v4().to_string();
        let create = || {
            f.stores
                .create_interactive_code_session(&f.project, "model", "provider", &new_id())
        };
        std::fs::remove_dir(&docs)?;
        assert!(create().is_err(), "a missing directory cannot bypass trust");
        std::fs::create_dir(&docs)?;
        f.stores.trust_project(&project_id, &folders)?;
        std::fs::remove_dir(&docs)?;
        assert!(f
            .stores
            .create_code_session(&f.project, "model", "provider", &new_id())
            .is_err());
        let session = create()?;
        let check = |session: &SessionDb| -> Result<()> {
            assert_eq!(session.excluded_project_folders()?, [folders[1].clone()]);
            let project = session.repository().workspace_project()?.unwrap();
            assert_eq!(project.id, project_id);
            assert_eq!(
                project.folders.iter().map(|p| &p.path).collect::<Vec<_>>(),
                [&folders[0], &folders[2]]
            );
            assert_eq!(session.code_selection()?.1.canonicalize()?, f.project);
            let _locks = session.execution_workspace_locks()?;
            Ok(())
        };
        check(&session)?;
        let child = || {
            f.stores.create_child_code_session(
                &f.project,
                "model",
                "provider",
                &new_id(),
                session.id(),
            )
        };
        check(&child()?)?;
        check(&f.stores.resume_code(session.id())?.0)?;
        check(&session.branch(&new_id(), Branch::Clear)?)?;
        session.enqueue_cli_input(crate::services::input_queue::QueueOrigin::User, "hello")?;
        assert_eq!(session.recall_cli_prompts()?, ["hello"]);
        assert!(matches!(f.missing(), ResumedWorkspace::Missing { .. }));
        assert_eq!(f.stores.projects()?[0].folders.len(), 3);
        std::fs::create_dir(&docs)?;
        check(&session)?;
        check(&child()?)?;
        assert!(create()?.excluded_project_folders()?.is_empty());
        std::fs::remove_dir(&docs)?;
        std::fs::write(&docs, "not a directory")?;
        assert!(create().is_err());
        #[cfg(unix)]
        {
            std::fs::remove_file(&docs)?;
            std::os::unix::fs::symlink(&extra, &docs)?;
            assert!(create().is_err());
            check(&session)?;
            std::fs::remove_dir(&extra)?;
            assert!(create().is_err(), "a broken symlink isn't a missing folder");
        }
        Ok(())
    }

    #[test]
    fn missing_project_folder_is_inspectable_but_not_resumable() {
        let fixture = Fixture::new();
        fixture.delete_project();
        let workspace = fixture.missing();
        let ResumedWorkspace::Missing {
            path,
            missing_path,
            reason,
        } = workspace
        else {
            panic!("expected a missing workspace: {workspace:?}");
        };
        assert_eq!(path, fixture.project);
        assert_eq!(missing_path, fixture.project);
        assert!(reason.contains("Directory no longer exists"), "{reason}");
        let error = fixture.strict_error();
        assert!(
            error.contains("Folder must be an existing absolute directory")
                || error.contains("Project folder is unavailable"),
            "{error}"
        );
    }

    #[test]
    fn missing_bound_worktree_is_inspectable_but_not_resumable() {
        let fixture = Fixture::new();
        let path = fixture.root.path().join("gone-worktree");
        fixture
            .stores
            .fixture_directory(|conn| -> Result<()> {
                conn.execute(
                    "INSERT INTO deepseek_code_conversation_worktrees(conversation_id,project_id,source_path,repo_path,path,branch)
                     SELECT id,project_id,workspace_path,workspace_path,?2,'agent/missing' FROM deepseek_code_conversations WHERE id=?1",
                    params![fixture.id, path.to_string_lossy()],
                )?;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let ResumedWorkspace::Missing {
            path: shown,
            missing_path,
            reason,
        } = fixture.missing()
        else {
            panic!("expected a missing worktree");
        };
        assert_eq!(shown, path);
        assert_eq!(missing_path, path);
        assert!(reason.contains("worktree"), "{reason}");
        assert!(fixture.strict_error().contains("worktree"), "{}", fixture.strict_error());
    }

    #[test]
    fn untrusted_and_archived_scope_never_becomes_read_only() {
        let fixture = Fixture::new();
        fixture.delete_project();
        fixture
            .stores
            .fixture_directory(|conn| -> Result<()> {
                conn.execute(
                    "UPDATE deepseek_code_project_folders SET trusted=0 WHERE project_id=(SELECT project_id FROM deepseek_code_conversations WHERE id=?1)",
                    params![fixture.id],
                )?;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let error = format!(
            "{:#}",
            fixture
                .stores
                .resume_code_for_inspection(&fixture.id)
                .err()
                .expect("untrusted")
        );
        assert!(error.contains("Trust all project folders"), "{error}");

        fixture
            .stores
            .fixture_directory(|conn| -> Result<()> {
                conn.execute(
                    "UPDATE deepseek_code_project_folders SET trusted=1 WHERE project_id=(SELECT project_id FROM deepseek_code_conversations WHERE id=?1)",
                    params![fixture.id],
                )?;
                conn.execute(
                    "UPDATE deepseek_code_conversations SET archived=1 WHERE id=?1",
                    params![fixture.id],
                )?;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let error = format!(
            "{:#}",
            fixture
                .stores
                .resume_code_for_inspection(&fixture.id)
                .err()
                .expect("archived session")
        );
        assert!(error.contains("Session is archived"), "{error}");
    }

    #[test]
    fn archived_project_and_non_code_sessions_remain_errors() {
        let fixture = Fixture::new();
        fixture.delete_project();
        fixture
            .stores
            .fixture_directory(|conn| -> Result<()> {
                conn.execute(
                    "UPDATE deepseek_code_projects SET is_archived=1 WHERE id=(SELECT project_id FROM deepseek_code_conversations WHERE id=?1)",
                    params![fixture.id],
                )?;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let error = format!(
            "{:#}",
            fixture
                .stores
                .resume_code_for_inspection(&fixture.id)
                .err()
                .expect("archived project")
        );
        assert!(
            error.contains("Select an active project before sending messages"),
            "{error}"
        );

        fixture
            .stores
            .fixture_directory(|conn| -> Result<()> {
                conn.execute(
                    "UPDATE deepseek_code_projects SET is_archived=0 WHERE id=(SELECT project_id FROM deepseek_code_conversations WHERE id=?1)",
                    params![fixture.id],
                )?;
                conn.execute(
                    "UPDATE deepseek_code_conversations SET workspace_mode='chat' WHERE id=?1",
                    params![fixture.id],
                )?;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let error = format!(
            "{:#}",
            fixture
                .stores
                .resume_code_for_inspection(&fixture.id)
                .err()
                .expect("non-code session")
        );
        assert!(
            error.contains("Only Code sessions can be resumed in CLI"),
            "{error}"
        );
    }

    #[test]
    fn an_existing_folder_with_a_changed_canonical_path_stays_an_error() {
        let fixture = Fixture::new();
        let altered = format!("{}/.", fixture.project.display());
        fixture
            .stores
            .fixture_directory(|conn| -> Result<()> {
                conn.execute(
                    "UPDATE deepseek_code_project_folders SET path=?2 WHERE project_id=(SELECT project_id FROM deepseek_code_conversations WHERE id=?1)",
                    params![fixture.id, altered],
                )?;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let error = format!(
            "{:#}",
            fixture
                .stores
                .resume_code_for_inspection(&fixture.id)
                .err()
                .expect("changed canonical path")
        );
        assert!(error.contains("Project folders have changed"), "{error}");
    }

    #[test]
    fn removed_add_dir_is_inspectable_but_blocks_execution_until_restored() -> Result<()> {
        let fixture = Fixture::new();
        let added = fixture.root.path().join("docs");
        std::fs::create_dir(&added)?;
        crate::services::session_workspace::change(
            &fixture.stores,
            &fixture.id,
            &fixture.project,
            added.to_str().unwrap(),
            true,
        )?;
        std::fs::remove_dir(&added)?;
        let ResumedWorkspace::Missing {
            path, missing_path, ..
        } = fixture.missing()
        else {
            panic!("expected missing session folder");
        };
        assert_eq!(path.canonicalize()?, fixture.project);
        assert!(missing_path.ends_with("docs"));
        assert!(fixture.strict_error().contains("docs"));
        std::fs::create_dir(&added)?;
        fixture.stores.resume_code(&fixture.id)?;
        Ok(())
    }

    #[test]
    fn removed_add_dir_still_requires_trust_for_the_excluded_folder() {
        let fixture = Fixture::new();
        let added = fixture.root.path().join("docs");
        // The private fixture owns the only session with this fresh ID. Admit it
        // once, then keep that shard across the change to the folder's trust.
        let shard = fixture.stores.open_session(&fixture.id).unwrap();
        fixture
            .stores
            .fixture_directory(|conn| {
                conn.execute(
                    "INSERT INTO deepseek_code_project_folders(project_id,path,trusted,sort_order)
                     SELECT project_id,?2,0,1 FROM deepseek_code_conversations WHERE id=?1",
                    params![fixture.id, added.to_string_lossy()],
                )
            })
            .unwrap()
            .unwrap();
        let error = shard
            .inspect_with_removed_roots(&[added])
            .err()
            .expect("a missing folder does not bypass trust");
        assert!(
            error.to_string().contains("Trust all project folders"),
            "{error}"
        );
    }

    #[test]
    fn multi_folder_project_reports_the_deleted_folder_and_rejects_a_changed_primary() {
        let fixture = Fixture::new();
        let primary = fixture.project.clone();
        let secondary = fixture.root.path().join("secondary");
        std::fs::create_dir(&secondary).unwrap();
        let secondary = secondary.canonicalize().unwrap();
        fixture
            .stores
            .fixture_directory(|conn| -> Result<()> {
                conn.execute(
                    "INSERT INTO deepseek_code_project_folders(project_id,path,trusted,sort_order)
                     SELECT project_id,?2,1,1 FROM deepseek_code_conversations WHERE id=?1",
                    params![fixture.id, secondary.to_string_lossy()],
                )?;
                Ok(())
            })
            .unwrap()
            .unwrap();
        std::fs::remove_dir_all(&secondary).unwrap();

        let ResumedWorkspace::Missing {
            path,
            missing_path,
            reason,
        } = fixture.missing()
        else {
            panic!("expected the deleted secondary folder");
        };
        assert_eq!(path, primary);
        assert_eq!(missing_path, secondary);
        assert!(
            reason.contains(&secondary.display().to_string()),
            "{reason}"
        );
        assert!(
            !reason.contains(&primary.display().to_string()),
            "{reason}"
        );

        // A surviving folder still has to keep its recorded canonical path.
        let altered = format!("{}/.", primary.display());
        fixture
            .stores
            .fixture_directory(|conn| -> Result<()> {
                conn.execute(
                    "UPDATE deepseek_code_project_folders SET path=?2 WHERE project_id=
                     (SELECT project_id FROM deepseek_code_conversations WHERE id=?1) AND sort_order=0",
                    params![fixture.id, altered],
                )?;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let error = format!(
            "{:#}",
            fixture
                .stores
                .resume_code_for_inspection(&fixture.id)
                .err()
                .expect("changed primary folder")
        );
        assert!(error.contains("Project folders have changed"), "{error}");
    }

    #[test]
    fn projectless_sessions_resolve_their_private_workspace() {
        let fixture = Fixture::new();
        fixture
            .stores
            .fixture_directory(|conn| -> Result<()> {
                conn.execute(
                    "UPDATE deepseek_code_conversations SET project_id=NULL,workspace_path=NULL WHERE id=?1",
                    params![fixture.id],
                )?;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let (row, workspace) = fixture
            .stores
            .open_session(&fixture.id)
            .unwrap()
            .code_selection_for_inspection()
            .unwrap();
        let ResumedWorkspace::Available(path) = workspace else {
            panic!("expected the private workspace");
        };
        assert!(path.is_dir());
        assert_eq!(row.workspace_path.as_deref(), path.to_str());
    }
}
