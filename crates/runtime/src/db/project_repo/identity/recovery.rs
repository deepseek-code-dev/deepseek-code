//! An occupied old path rules out automatic reconnection. Only offer a move
//! when the original directory and its marker can both be verified locally.
use super::*;
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkspaceConflict {
    #[error("Project directory was replaced; start dcl interactively in the original project's new directory or update the primary folder in project settings")]
    Replaced(String),
    #[error("Project is already registered at another path; start dcl interactively here to verify the move")]
    Moved(String),
}

/// Both choices reconnect the verified original. Only NewProject claims the replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryTarget {
    Original,
    NewProject,
}

/// A preview, not a grant. Never hold a database writer across the prompt.
#[derive(Debug)]
pub struct WorkspaceRecovery {
    id: String,
    old: PathBuf,
    moved: PathBuf,
    original_identity: String,
    replacement_identity: String,
    replacement_marker: Option<String>,
    from_replacement: bool,
}

impl WorkspaceRecovery {
    pub fn old_path(&self) -> &Path {
        &self.old
    }

    pub fn moved_path(&self) -> &Path {
        &self.moved
    }

    pub fn can_create_new_project(&self) -> bool {
        self.from_replacement
    }

    pub(crate) fn target_path(&self, target: RecoveryTarget) -> Result<&Path> {
        match target {
            RecoveryTarget::Original => Ok(&self.moved),
            RecoveryTarget::NewProject => {
                ensure!(
                    self.from_replacement,
                    "Cannot trust a folder outside the launch directory"
                );
                Ok(&self.old)
            }
        }
    }

    pub(crate) fn preview(
        conn: &Connection,
        conflict: &WorkspaceConflict,
        launch: &Path,
    ) -> Result<Option<Self>> {
        let launch = dunce::canonicalize(launch)?;
        let (id, from_replacement) = match conflict {
            WorkspaceConflict::Replaced(id) => (id, true),
            WorkspaceConflict::Moved(id) => (id, false),
        };
        let Some(project) = get_project(conn, id)? else {
            return Ok(None);
        };
        let Some(primary) = project.folders.first() else {
            return Ok(None);
        };
        let old = PathBuf::from(&primary.path);
        if project.is_archived
            || !primary.trusted
            || project.workspace_path.as_ref() != Some(&primary.path)
            || (launch == old) != from_replacement
            || dunce::canonicalize(&old)? != old
        {
            return Ok(None);
        }
        let Some(original_identity) = stored(conn, id)? else {
            return Ok(None);
        };
        let replacement = SafeDir::root(&old)?;
        let replacement_identity = fingerprint(&replacement)?;
        if original_identity == replacement_identity || original_identity.ends_with(":readonly") {
            return Ok(None);
        }
        let mut replacement_marker = None;
        let moved = if from_replacement {
            // A common layout change is repo -> repo/repo. Never follow links,
            // search recursively, or read markers from unrelated directories.
            replacement_marker = read(&replacement)?;
            let child = std::fs::read_dir(&old)?.take(1024).find_map(|entry| {
                let entry = entry.ok()?;
                if !entry.file_type().ok()?.is_dir() {
                    return None;
                }
                let name = entry.file_name();
                let dir = replacement.child_existing(name.to_str()?).ok()?;
                (fingerprint(&dir).ok()? == original_identity).then(|| old.join(name))
            });
            let Some(child) = child else { return Ok(None) };
            child
        } else {
            launch
        };
        let plan = Self {
            id: id.clone(),
            old,
            moved,
            original_identity,
            replacement_identity,
            replacement_marker,
            from_replacement,
        };
        plan.verify(conn)?;
        Ok(Some(plan))
    }

    fn verify(&self, conn: &Connection) -> Result<()> {
        let original = SafeDir::root(&self.moved)?;
        let replacement = SafeDir::root(&self.old)?;
        // The marker is durable before the intent commits. A retry may reuse
        // an unbound marker, never another project's registration or memory.
        if let Some(id) = &self.replacement_marker {
            ensure!(
                get_project(conn, id)?.is_none(),
                "Replacement already belongs to a project"
            );
            check_unbound_memory(conn, id)?;
        }
        ensure!(
            dunce::simplified(original.path()) == self.moved
                && dunce::simplified(replacement.path()) == self.old
                && fingerprint(&original)? == self.original_identity
                && read(&original)?.as_ref() == Some(&self.id)
                && fingerprint(&replacement)? == self.replacement_identity
                && (!self.from_replacement || read(&replacement)? == self.replacement_marker)
                && stored(conn, &self.id)?.as_ref() == Some(&self.original_identity)
                && registered_workspace(conn, &self.old)?.is_some_and(|p| {
                    p.id == self.id
                        && p.folders
                            .first()
                            .is_some_and(|f| f.trusted && Path::new(&f.path) == self.old)
                })
                && registered_workspace(conn, &self.moved)?.is_none(),
            "Cannot verify the project move; check both directories before continuing"
        );
        Ok(())
    }

    /// Run in the new session's create-intent transaction, after confirmation.
    pub(crate) fn apply(
        &self,
        conn: &Connection,
        launch: &Path,
        target: RecoveryTarget,
    ) -> Result<Workspace> {
        ensure!(
            dunce::simplified(launch) == self.target_path(target)?,
            "Launch directory changed"
        );
        self.verify(conn)?;
        let project = relocate(
            conn,
            &self.id,
            &self.old,
            &self.moved,
            &chrono::Utc::now().to_rfc3339(),
        )?;
        if target == RecoveryTarget::Original {
            return Ok(Workspace::Existing(project, Vec::new()));
        }

        // Pin a fresh marker before looking up ancestors: an already trusted
        // grandparent must not absorb the new project or supply its memory.
        let root = SafeDir::root(&self.old)?;
        let id = self
            .replacement_marker
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        ensure!(
            dunce::simplified(root.path()) == self.old
                && fingerprint(&root)? == self.replacement_identity
                && claim(&root, &id)?.as_ref() == Some(&id),
            "Cannot register the replacement directory as a separate project"
        );
        let identity = prepare_identity(&id, &root, Some(&id))?;
        Ok(Workspace::New(Reservation {
            id,
            path: self
                .old
                .to_str()
                .context("Invalid workspace path")?
                .to_owned(),
            identity: Some(identity),
        }))
    }
}
