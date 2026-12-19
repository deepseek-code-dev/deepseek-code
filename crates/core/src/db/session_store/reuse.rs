//! Idle session connections, kept only while a turn holds the session's WAL or
//! a host is starting.
//! Opening one parses the whole schema again, and a turn runs hundreds of
//! short transactions. Every checkout still verifies the file and manifest.
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

type File = (u64, u64);

#[derive(Default)]
struct Idle {
    holds: usize,
    // At most one reader and one writer, so a held session costs a fixed
    // number of descriptors.
    connections: Vec<(OpenFlags, File, Connection)>,
}

static IDLE: LazyLock<Mutex<HashMap<PathBuf, Idle>>> = LazyLock::new(Default::default);

/// Allows reuse for one session file. The last hold closes what is idle.
pub(super) struct Hold(PathBuf);

impl Hold {
    pub fn new(path: &Path) -> Self {
        IDLE.lock().unwrap().entry(path.into()).or_default().holds += 1;
        Self(path.into())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        // Closing may checkpoint, so do it after the registry is released.
        let _closed = {
            let mut idle = IDLE.lock().unwrap();
            let Some(entry) = idle.get_mut(&self.0) else {
                return;
            };
            entry.holds -= 1;
            (entry.holds == 0).then(|| idle.remove(&self.0))
        };
    }
}

pub(super) fn take(path: &Path, mode: OpenFlags, file: File) -> Option<Connection> {
    let (_, found, connection) = {
        let mut idle = IDLE.lock().unwrap();
        let connections = &mut idle.get_mut(path)?.connections;
        let at = connections.iter().position(|(kept, ..)| *kept == mode)?;
        connections.swap_remove(at)
    };
    (found == file).then_some(connection)
}

pub(super) fn put(path: &Path, mode: OpenFlags, file: File, connection: Connection) {
    if !connection.is_autocommit() {
        return;
    }
    let mut idle = IDLE.lock().unwrap();
    if let Some(entry) = idle.get_mut(path) {
        if !entry.connections.iter().any(|(kept, ..)| *kept == mode) {
            entry.connections.push((mode, file, connection));
            return;
        }
    }
    drop(idle);
    drop(connection);
}

#[cfg(test)]
pub(super) fn idle(path: &Path) -> usize {
    IDLE.lock()
        .unwrap()
        .get(path)
        .map_or(0, |entry| entry.connections.len())
}
