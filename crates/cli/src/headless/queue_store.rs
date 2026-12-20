//! The worker drains session input_queue itself. App-server submissions must
//! stay editable until claimed here, including before a session DB exists.
use super::{DclEngine, Result, Value};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};

pub(super) struct Store(Connection);

impl DclEngine {
    pub(super) fn queue_store(&self) -> Result<Store> {
        let dir = self.0.data_dir.join("data");
        std::fs::create_dir_all(&dir)?;
        let db = Connection::open(dir.join("app-server.sqlite3"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS threads (
                id TEXT PRIMARY KEY, cwd TEXT, git_info TEXT,
                revision INTEGER NOT NULL DEFAULT 0, queue TEXT NOT NULL DEFAULT 'null'
            );
            CREATE TABLE IF NOT EXISTS thread_inputs (
                thread TEXT NOT NULL, message TEXT NOT NULL, identity TEXT NOT NULL,
                PRIMARY KEY(thread, message)
            )",
        )?;
        Ok(Store(db))
    }
}

impl Store {
    pub(super) fn inputs(&self, id: &str) -> Result<Value> {
        let mut statement = self
            .0
            .prepare("SELECT message, identity FROM thread_inputs WHERE thread=?1")?;
        let mut rows = statement.query([id])?;
        let mut inputs = serde_json::Map::new();
        while let Some(row) = rows.next()? {
            inputs.insert(
                row.get(0)?,
                serde_json::from_str(&row.get::<_, String>(1)?)?,
            );
        }
        Ok(Value::Object(inputs))
    }

    pub(super) fn save_input(&self, id: &str, message: &str, identity: &Value) -> Result<()> {
        self.0.execute(
            "INSERT OR IGNORE INTO thread_inputs(thread, message, identity) VALUES (?1, ?2, ?3)",
            params![id, message, identity.to_string()],
        )?;
        Ok(())
    }

    pub(super) fn metadata(&self, id: &str) -> Result<Option<(PathBuf, Value)>> {
        let row = self
            .0
            .query_row(
                "SELECT cwd, git_info FROM threads WHERE id=?1 AND cwd IS NOT NULL",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        row.map(|(cwd, git)| Ok((PathBuf::from(cwd), serde_json::from_str(&git)?)))
            .transpose()
    }

    pub(super) fn save_metadata(&self, id: &str, cwd: &Path, git: &Value) -> Result<()> {
        self.0.execute(
            "INSERT INTO threads(id, cwd, git_info) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET cwd=excluded.cwd, git_info=excluded.git_info",
            params![id, cwd.to_string_lossy(), git.to_string()],
        )?;
        Ok(())
    }

    pub(super) fn queue(&self, id: &str) -> Result<(i64, Value)> {
        let row = self
            .0
            .query_row(
                "SELECT revision, queue FROM threads WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        match row {
            Some((revision, queue)) => Ok((revision, serde_json::from_str(&queue)?)),
            None => Ok((0, Value::Null)),
        }
    }

    pub(super) fn save_queue(&self, id: &str, revision: i64, queue: &Value) -> Result<()> {
        let changed = self.0.execute(
            "INSERT INTO threads(id, revision, queue) VALUES (?1, 1, ?2)
             ON CONFLICT(id) DO UPDATE SET revision=revision+1, queue=excluded.queue
             WHERE revision=?3",
            params![id, queue.to_string(), revision],
        )?;
        anyhow::ensure!(
            changed == 1,
            "queue changed in another app-server; refresh and retry"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::{Engine, RuntimePaths};
    use serde_json::json;

    #[test]
    fn queue_before_first_turn_survives_reopen_and_rejects_stale_claims() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let open = || DclEngine(RuntimePaths::new(dir.path().to_owned()).unwrap());
        let git = json!({"branch":"main"});
        let queue = json!({"paused":true,"items":[{"id":"queued"}]});
        open().save_thread_queue("t", 0, &queue)?;
        let identity = json!({"turn":"live","id":"live-user","clientId":"phone"});
        open().save_thread_input("t", "row", &identity)?;
        assert_eq!(open().thread_inputs("t")?["row"], identity);
        assert_eq!(open().thread_inputs("other")?, json!({}));
        open().save_thread_metadata("t", dir.path(), &git)?;
        assert_eq!(open().thread_queue("t")?, Some((1, queue)));
        open().save_thread_queue("t", 1, &Value::Null)?;
        assert!(open().save_thread_queue("t", 1, &Value::Null).is_err());
        assert_eq!(open().thread_queue("t")?, Some((2, Value::Null)));
        assert_eq!(
            open().thread_metadata("t")?,
            Some((dir.path().to_owned(), git))
        );
        Ok(())
    }
}
