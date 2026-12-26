//! Editable submissions live in the native shard, not the Worker input queue.
use super::{DclEngine, Result, RuntimePaths};
use clap::Parser;
use deepseek_code_core::db::session_store::SessionDb;
use std::{fs::File, path::Path};

pub(super) fn create_app_session(paths: &RuntimePaths, id: &str, cwd: &Path) -> Result<SessionDb> {
    let cli = crate::args::Cli::try_parse_from(["dcl"])?;
    let (model, provider) = crate::config::select(&cli, paths, None, None)
        .map(|selection| (selection.model, selection.provider_id))
        .unwrap_or_default();
    let session = paths
        .open_stores()?
        .create_code_session(cwd, &model, &provider, id)?;
    // The child resumes this session, so it does not apply the default itself.
    crate::config::apply_default_effort(paths, &session)?;
    Ok(session)
}

impl DclEngine {
    pub(super) fn bound_session(&self, id: &str, instance: Option<&str>) -> Result<SessionDb> {
        let instance = instance.ok_or_else(|| anyhow::anyhow!("No session for thread {id}"))?;
        self.0.open_stores()?.open_recorded(id, instance)
    }

    pub(super) fn claim_lock(&self, instance: &str) -> Result<File> {
        let key = uuid::Uuid::parse_str(instance)?;
        let dir = self.0.layout().lock_path("app-server");
        std::fs::create_dir_all(&dir)?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(key.to_string()))?;
        deepseek_code_core::fs::try_lock_file(&file)?;
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::Engine;
    use serde_json::{json, Value};

    #[test]
    fn queue_before_first_turn_survives_reopen_and_rejects_stale_claims() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let open = || DclEngine(RuntimePaths::new(dir.path().to_owned()).unwrap());
        let id = uuid::Uuid::new_v4().to_string();
        let instance = open().create_thread(&id, dir.path())?.unwrap();
        let git = json!({"branch":"main"});
        let queue = json!({"paused":true,"items":[{"id":"queued"}]});
        open().save_thread_queue(&id, &instance, 0, &queue)?;
        open().save_thread_metadata(&id, Some(&instance), &git)?;
        assert_eq!(open().thread_queue(&id, Some(&instance))?, Some((1, queue)));
        assert!(open()
            .save_thread_queue(&id, &instance, 0, &Value::Null)
            .is_err());
        assert_eq!(
            open().thread_metadata(&id)?,
            Some((dir.path().canonicalize()?, git))
        );
        let guard = open().lock_thread_queue(&instance)?;
        assert!(open().lock_thread_queue(&instance).is_err());
        drop(guard);
        drop(open().lock_thread_queue(&instance)?);
        open().bound_session(&id, Some(&instance))?.delete()?;
        assert!(open().thread_metadata(&id)?.is_none());
        let new = open().create_thread(&id, dir.path())?.unwrap();
        assert!(open()
            .save_thread_queue(&id, &instance, 0, &Value::Null)
            .is_err());
        assert_eq!(
            open().thread_queue(&id, Some(&new))?,
            Some((0, Value::Null))
        );
        Ok(())
    }
}
