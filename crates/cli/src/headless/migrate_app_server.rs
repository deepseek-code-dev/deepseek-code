//! One-way cutover. Stop old servers and back up the entire data root first
//! (including state/locks). Keep app-server.sqlite3 and any SQLite sidecars in
//! place as an offline backup. After completion we never open them again.
//! To roll back, stop all writers and restore that whole pre-upgrade snapshot
//! with the old binary. Reopening just the old queue can replay completed work;
//! reconcile post-upgrade submissions separately before resuming execution.

use anyhow::{Context, Result};
use deepseek_code_core::{fs::lock_file, runtime::RuntimePaths};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Path;

const LEGACY: &str = "app-server.sqlite3";
const PROGRESS: &str = "app-server.migration.json";

// Rows are processed in binary ID order. Only newly created, unmapped
// sessions need a checkpoint: mapped imports have their own shard marker.
#[derive(Deserialize, Serialize)]
enum Progress {
    Created { id: String, incarnation: String },
    Complete,
}

impl Progress {
    fn save(&self, dir: &Path) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, self)?;
        file.as_file().sync_all()?;
        file.persist(dir.join(PROGRESS))?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    }
}

pub(super) fn migrate(paths: &RuntimePaths) -> Result<()> {
    let dir = paths.data_dir.join("data");
    let legacy = dir.join(LEGACY);
    if !dir.join(PROGRESS).try_exists()? && !legacy.try_exists()? {
        return Ok(());
    }
    // A stable inode separate from both SQLite and the replaced checkpoint.
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("app-server.migration.lock"))?;
    lock_file(&lock)?;
    let (start, created) = match fs::read(dir.join(PROGRESS)) {
        Ok(bytes) => match serde_json::from_slice(&bytes)? {
            Progress::Complete => return Ok(()),
            Progress::Created { id, incarnation } => (id, Some(incarnation)),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => (String::new(), None),
        Err(e) => return Err(e.into()),
    };

    let mut db = Connection::open_with_flags(&legacy, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("open offline App Server database {}", legacy.display()))?;
    let tx = db.transaction()?;
    let stores = paths.open_stores()?;
    // Input identities can exist without a queue or a metadata row when a
    // native conversation was resumed directly by a shared server.
    let mut threads = tx.prepare(
        "SELECT ids.id, cwd, git_info, coalesce(revision, 0), coalesce(queue, 'null')
         FROM (SELECT id FROM threads UNION SELECT thread FROM thread_inputs) ids
         LEFT JOIN threads USING(id) WHERE ids.id >= ?1 ORDER BY ids.id",
    )?;
    let mut inputs = tx.prepare("SELECT message, identity FROM thread_inputs WHERE thread=?1")?;
    let mut rows = threads.query([&start])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let quarantine = |reason: &str| {
            eprintln!(
                "App Server: quarantined thread {id:?} in {}: {reason}; legacy queue will not run",
                legacy.display()
            );
        };
        let mut identities = Map::new();
        let mut messages = inputs.query([&id])?;
        while let Some(message) = messages.next()? {
            identities.insert(
                message.get(0)?,
                serde_json::from_str(&message.get::<_, String>(1)?)?,
            );
        }
        let git = row.get::<_, Option<String>>(2)?;
        let git: Value = serde_json::from_str(git.as_deref().unwrap_or("null"))?;
        let revision: i64 = row.get(3)?;
        let queue: Value = serde_json::from_str(&row.get::<_, String>(4)?)?;
        let exists = stores.global().conversation(&id)?.is_some();
        let session = if exists {
            let session = stores.open_session(&id)?;
            if identities.is_empty()
                && !(id == start && created.as_deref() == Some(session.incarnation()))
            {
                // Also covers a crash after native creation but before the
                // checkpoint. Never infer ownership from an empty transcript.
                quarantine("existing session without proof of identity");
                continue;
            }
            session
        } else {
            // Legacy thread/start generated canonical UUIDs; these are their
            // own native storage keys. Never join an arbitrary ID to a path.
            let canonical = uuid::Uuid::parse_str(&id).is_ok_and(|v| v.to_string() == id);
            if !canonical || !identities.is_empty() || (id == start && created.is_some()) {
                quarantine("missing native session, not a new empty thread");
                continue;
            }
            let cwd = row
                .get::<_, Option<String>>(1)?
                .map(std::path::PathBuf::from);
            let Some(cwd) = cwd.filter(|p| p.is_absolute() && p.is_dir()) else {
                quarantine("missing original workspace");
                continue;
            };
            // Mirror Stores::try_key_lock allocation. Native deletion keeps
            // this file forever. create_new also catches a concurrent creator
            // between the directory lookup and this reservation. Never unlink.
            let key = stores.layout().lock_path("session").join(&id);
            match File::create_new(key) {
                Ok(file) => file.sync_all()?,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    quarantine("native lifecycle key exists; possibly deleted session");
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
            let session = super::create_app_session(paths, &id, &cwd)?;
            Progress::Created {
                id: id.clone(),
                incarnation: session.incarnation().to_owned(),
            }
            .save(&dir)?;
            session
        };
        if !session.import_app_server(&git, revision, &queue, &Value::Object(identities))? {
            quarantine("shard already has App Server data or no native user message matched");
        }
    }
    Progress::Complete.save(&dir)
}

#[cfg(test)]
mod tests;
