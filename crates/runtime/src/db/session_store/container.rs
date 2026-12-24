//! iOS gives an app's private directory a new path when the app is updated, while
//! projects and conversations keep absolute paths. They follow the directory.
use super::Stores;
use crate::db::project_repo;
use anyhow::{Context, Result};
use rusqlite::params;
use std::path::Path;

const RECORD: &str = "container-path";

impl Stores {
    /// Notes where the app's private directory is now. If it was elsewhere the
    /// last time, stored paths inside it are changed to match. Call this before
    /// anything uses them.
    pub fn follow_container(&self, container: &Path) -> Result<()> {
        let container = dunce::canonicalize(container)?;
        let new = container.to_str().context("Invalid container path")?;
        let record = self.layout().state_dir(RECORD);
        let old = match std::fs::read_to_string(&record) {
            Ok(old) => old,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        if old == new {
            return Ok(());
        }
        // A path that still exists did not move here.
        if !old.is_empty() && !Path::new(&old).try_exists()? {
            self.move_paths(&old, new)?;
        }
        if let Some(parent) = record.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(record, new)?;
        Ok(())
    }

    fn move_paths(&self, old: &str, new: &str) -> Result<()> {
        self.global().write("move container", "", false, |c| {
            for (table, column, also) in [
                ("projects", "workspace_path", ""),
                ("project_folders", "path", ""),
                (
                    "conversations",
                    "workspace_path",
                    ",metadata_revision=metadata_revision+1",
                ),
            ] {
                c.execute(
                    &format!(
                        "UPDATE deepseek_code_{table} SET {column}=?2||substr({column},length(?1)+1){also}
                         WHERE {column}=?1 OR substr({column},1,length(?1)+1)=?1||'/'"
                    ),
                    params![old, new],
                )?;
            }
            // The system may have copied the files, which changes their identity.
            for project in project_repo::list_projects(c)? {
                let moved = project
                    .workspace_path
                    .as_deref()
                    .is_some_and(|path| Path::new(path).starts_with(new));
                if moved {
                    if let Err(error) = project_repo::rebind_moved(c, &project.id) {
                        tracing::warn!(%error, "A moved project has to be selected again");
                    }
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::session_store::Projects;
    use std::fs;

    fn copy(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// The directory gets a new path, by a rename or by a copy.
    #[test]
    fn projects_follow_the_apps_directory() -> Result<()> {
        for copied in [false, true] {
            let root = tempfile::tempdir()?;
            let root = dunce::canonicalize(root.path())?;
            // The new name is longer and starts like the old one.
            let (old, new) = (root.join("App-1"), root.join("App-1-更新"));
            let outside = root.join("elsewhere");
            fs::create_dir_all(old.join("Documents/demo/src"))?;
            fs::create_dir_all(&outside)?;
            let id = uuid::Uuid::new_v4().to_string();
            let (project, other) = {
                let db = Stores::open(&old.join("Library/data"))?;
                db.follow_container(&old)?;
                let project = db.open_workspace(&old.join("Documents/demo"))?;
                db.create_code_session(&old.join("Documents/demo/src"), "m", "p", &id)?;
                (project, db.open_workspace(&outside)?)
            };
            if copied {
                copy(&old, &new);
                fs::remove_dir_all(&old)?;
            } else {
                fs::rename(&old, &new)?;
            }
            let db = Stores::open(&new.join("Library/data"))?;
            assert!(db.trusted_project(&project.id).is_err());
            db.follow_container(&new)?;
            let moved = db.trusted_project(&project.id)?;
            let demo = new.join("Documents/demo");
            assert_eq!(moved.workspace_path.as_deref(), demo.to_str());
            assert_eq!(moved.folders[0].path, demo.to_str().unwrap());
            assert!(moved.folders[0].trusted);
            assert_eq!(db.open_workspace(&demo)?.id, project.id);
            assert_eq!(db.open_session(&id)?.workspace()?, demo.join("src"));
            assert_eq!(
                db.trusted_project(&other.id)?.workspace_path.as_deref(),
                outside.to_str()
            );
            // Nothing changes while the directory stays where it is.
            db.follow_container(&new)?;
            assert_eq!(db.projects()?.len(), 2);
        }
        Ok(())
    }
}
