//! SQLite files that this process must not open as plain files.
//!
//! POSIX drops every lock a process holds on a file as soon as the process closes
//! any descriptor of it. Reading the database of the running session therefore
//! releases SQLite's own locks. The next process to open it believes that nobody
//! uses it and truncates the shared memory this process still has mapped, which
//! ends this process with SIGBUS. Searches and reads that run in this process ask
//! here first. The answer comes from names alone, since opening is the problem.
use std::path::{Path, PathBuf};

const SIDECARS: [&str; 3] = ["-shm", "-wal", "-journal"];
const EXTENSIONS: [&str; 4] = ["db", "sqlite", "sqlite3", "db3"];

pub(crate) const REASON: &str =
    "is a SQLite database in use, which cannot be read as a plain file; query it with sqlite3";

/// Said once when a search skipped databases of the data directory, so that no
/// match there is not taken for proof that a session or setting does not exist.
pub(crate) const SKIPPED: &str = "Skipped the SQLite databases of DeepSeek Code's data directory \
(sessions are in data/sessions/ID/session.db). Query them with sqlite3; the dc-docs skill describes their tables.";

/// Whether `path` is a database in use, one of its side files, or any database of
/// the data directory, since those can be opened at any moment.
pub(crate) fn in_use(path: &Path) -> bool {
    let target = path.is_symlink().then(|| path.canonicalize().ok()).flatten();
    let path = target.as_deref().unwrap_or(path);
    let Some(name) = path.file_name().map(|name| name.to_string_lossy()) else {
        return false;
    };
    let with = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    if SIDECARS.iter().any(|suffix| with(suffix).exists()) {
        return true;
    }
    let side = SIDECARS.iter().find_map(|suffix| name.strip_suffix(suffix));
    if side.is_some_and(|base| path.with_file_name(base).exists()) {
        return true;
    }
    let database = Path::new(side.unwrap_or(&name));
    database
        .extension()
        .is_some_and(|found| EXTENSIONS.iter().any(|known| found.eq_ignore_ascii_case(known)))
        && in_data_dir(path)
}

pub(crate) fn in_data_dir(path: &Path) -> bool {
    let Ok(root) = crate::runtime::resolve_default_data_dir() else {
        return false;
    };
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    real(path).starts_with(real(&root))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn databases_in_use_are_recognised_without_opening_them() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let db = rusqlite::Connection::open(at("live.db")).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1);")
            .unwrap();
        for name in ["closed.db", "notes-wal", "a.rs", "rollback", "rollback-journal"] {
            std::fs::write(at(name), "text").unwrap();
        }
        for (name, expected) in [
            ("live.db", true),
            ("live.db-shm", true),
            ("live.db-wal", true),
            ("rollback", true),
            ("rollback-journal", true),
            ("closed.db", false),
            ("notes-wal", false),
            ("a.rs", false),
        ] {
            assert_eq!(in_use(&at(name)), expected, "{name}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(at("live.db"), at("link")).unwrap();
            assert!(in_use(&at("link")));
        }
        drop(db);
        assert!(!in_use(&at("live.db")), "closed cleanly, so it is an ordinary file again");
        // In the data directory a closed database can be opened at any moment.
        let scope =
            crate::runtime::AccountScope { data_dir: dir.path().to_owned(), confined: false };
        crate::runtime::with_scope_sync(scope, || {
            assert!(in_use(&at("closed.db")));
            assert!(!in_use(&at("a.rs")));
        });
    }
}
