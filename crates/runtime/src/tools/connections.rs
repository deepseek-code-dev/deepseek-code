//! The saved service connections (`<data_dir>/data/connections.sqlite`), shared by the
//! database and SSH tools and edited in `/db-config` and `/ssh-config`.
use super::{database, ssh};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// A connection as a form shows it. Empty text stands for a missing value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Saved {
    /// `ssh`, or the database engine: `mysql`, `postgres` or `sqlite`.
    pub kind: String,
    pub name: String,
    pub host: String,
    pub port: String,
    pub username: String,
    pub password: String,
    /// The default database, the SQLite file, or the SSH private key file.
    pub target: String,
}

pub const ENGINES: [&str; 3] = ["mysql", "postgres", "sqlite"];
pub const SSH: &str = "ssh";

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("data").join("connections.sqlite")
}

pub(super) fn default_path() -> Result<PathBuf> {
    Ok(path(&crate::runtime::resolve_default_data_dir()?))
}

pub(super) fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating directory {}", parent.display()))?;
    }
    let conn = Connection::open(path)
        .with_context(|| format!("Opening connection store {}", path.display()))?;
    // It holds passwords. SQLite gives its journal files the same mode.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA busy_timeout = 5000;",
    )?;
    conn.execute_batch(database::SCHEMA)?;
    conn.execute_batch(ssh::SCHEMA)?;
    Ok(conn)
}

fn table(kind: &str) -> &'static str {
    if kind == SSH {
        "ssh_connections"
    } else {
        "db_connections"
    }
}

/// The SSH connections, or those of every database engine, by name.
pub fn list(data_dir: &Path, ssh: bool) -> Result<Vec<Saved>> {
    let path = path(data_dir);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let conn = open(&path)?;
    let sql = if ssh {
        "SELECT 'ssh', name, host, port, username, password, identity_file
         FROM ssh_connections ORDER BY name"
    } else {
        "SELECT engine, name, host, port, username, password, database_name
         FROM db_connections ORDER BY name"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |row| {
        let text = |index| {
            Ok::<_, rusqlite::Error>(row.get::<_, Option<String>>(index)?.unwrap_or_default())
        };
        Ok(Saved {
            kind: text(0)?,
            name: text(1)?,
            host: text(2)?,
            port: row
                .get::<_, Option<i64>>(3)?
                .map(|port| port.to_string())
                .unwrap_or_default(),
            username: text(4)?,
            password: text(5)?,
            target: text(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Saves a new connection, or replaces the one named `previous`, under the same
/// rules as the tools. Never overwrites another connection.
pub fn save(data_dir: &Path, previous: Option<&str>, saved: &Saved, cwd: &str) -> Result<String> {
    let name = saved.name.trim();
    let port = match saved.port.trim() {
        "" => Value::Null,
        port => json!(port
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .context("Invalid port")?),
    };
    let input = json!({
        "name": name, "host": saved.host, "port": port, "username": saved.username,
        "password": (!saved.password.is_empty()).then_some(&saved.password),
        "database": saved.target, "path": saved.target, "identity_file": saved.target,
    });
    let mut conn = open(&path(data_dir))?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let table = table(&saved.kind);
    if let Some(previous) = previous {
        tx.execute(&format!("DELETE FROM {table} WHERE name = ?1"), [previous])?;
    }
    let taken: bool = tx.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE name = ?1)"),
        [name],
        |row| row.get(0),
    )?;
    ensure!(!taken, "A connection named `{name}` already exists");
    match saved.kind.as_str() {
        SSH => ssh::insert(&tx, &ssh::profile_from_input(&input, cwd)?)?,
        kind if ENGINES.contains(&kind) => {
            database::insert(&tx, &database::record_from_input(kind, &input, cwd)?)?;
        }
        other => bail!("Unknown connection type `{other}`"),
    }
    tx.commit()?;
    Ok(name.to_owned())
}

pub fn delete(data_dir: &Path, saved: &Saved) -> Result<()> {
    open(&path(data_dir))?.execute(
        &format!("DELETE FROM {} WHERE name = ?1", table(&saved.kind)),
        [&saved.name],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_and_tools_share_one_private_store() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        assert!(list(data, true).unwrap().is_empty());
        assert!(!path(data).exists());
        let text = str::to_owned;
        let host = Saved {
            kind: text(SSH),
            name: text("box"),
            host: text("root@10.0.0.2"),
            password: text("p w"),
            ..Default::default()
        };
        save(data, None, &host, "/").unwrap();
        let saved = list(data, true).unwrap();
        assert_eq!((&*saved[0].host, &*saved[0].username), ("10.0.0.2", "root"));
        assert_eq!((&*saved[0].password, &*saved[0].port), ("p w", ""));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = path(data).metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let database = |kind: &str, name: &str| Saved {
            kind: text(kind),
            name: text(name),
            host: text("db.local"),
            username: text("app"),
            target: text("/shop.db"),
            ..Default::default()
        };
        // An SSH connection may have the same name; another database may not.
        save(data, None, &database("postgres", "box"), "/").unwrap();
        save(data, None, &database("sqlite", "local"), "/").unwrap();
        let error = save(data, Some("local"), &database("mysql", "box"), "/").unwrap_err();
        assert!(error.to_string().contains("already exists"));
        let rows = list(data, false).unwrap();
        assert_eq!(rows.len(), 2, "a failed save changes nothing");
        assert_eq!((&*rows[0].port, &*rows[1].host), ("5432", ""));

        save(data, Some("local"), &database("mysql", "renamed"), "/").unwrap();
        let rows = list(data, false).unwrap();
        assert_eq!((&*rows[1].name, &*rows[1].port), ("renamed", "3306"));
        for (field, value) in [
            ("port", "0"),
            ("port", "x"),
            ("host", " "),
            ("kind", "oracle"),
        ] {
            let mut wrong = database("mysql", "wrong");
            match field {
                "port" => wrong.port = text(value),
                "host" => wrong.host = text(value),
                _ => wrong.kind = text(value),
            }
            assert!(save(data, None, &wrong, "/").is_err(), "{field} {value}");
        }
        delete(data, &rows[0]).unwrap();
        assert_eq!(list(data, false).unwrap().len(), 1);
        assert_eq!(list(data, true).unwrap().len(), 1);
    }
}
