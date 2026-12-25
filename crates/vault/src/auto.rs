//! Unlocks a master-password Vault while a dcl or Desktop of this user runs.
//!
//! The key lies on this computer, so whoever can read the user's files can open
//! the Vault. That is the price of never asking; the user pays it by turning
//! this on in `/vault`. No process caches the key: each use checks the shared
//! lock first, so locking one window locks all of them at once.
use crate::storage::{random, Key};
use anyhow::{ensure, Context, Result};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        LazyLock, Mutex,
    },
};

/// Held shared by every running window. The first one starts unlocked.
const USERS: &str = "auto-unlock.users";
const KEY: &str = "auto-unlock.key";
const LOCKED: &str = "auto-unlock.locked";

static JOINED: LazyLock<Mutex<HashMap<PathBuf, File>>> = LazyLock::new(Default::default);
static DESKTOP: AtomicBool = AtomicBool::new(false);

/// Marks this process as the Desktop application, which has no terminal.
pub fn set_desktop() {
    DESKTOP.store(true, Ordering::Relaxed);
}

pub fn is_desktop() -> bool {
    DESKTOP.load(Ordering::Relaxed)
}

/// Whether a user sits in front of this process.
pub(crate) fn has_window() -> bool {
    if is_desktop() {
        return true;
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return crate::shared::top_level_terminal();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        use std::io::IsTerminal;
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
    }
}

fn beside(db: &Path, name: &str) -> PathBuf {
    db.with_file_name(name)
}

fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options
}

pub(crate) fn enabled(db: &Path) -> bool {
    beside(db, KEY).symlink_metadata().is_ok_and(|meta| meta.is_file())
}

/// Counts this process among the running windows until it exits, however it exits.
pub(crate) fn join(db: &Path) -> Result<()> {
    let mut joined = JOINED.lock().unwrap();
    if joined.contains_key(db) {
        return Ok(());
    }
    let open = || {
        private(OpenOptions::new().read(true).write(true).create(true).truncate(false))
            .open(beside(db, USERS))
    };
    let first = open()?;
    if first.try_lock().is_ok() {
        // Nobody else runs, so a lock left behind has served its purpose.
        unlock(db)?;
    }
    drop(first);
    let file = open()?;
    file.lock_shared()?;
    joined.insert(db.to_owned(), file);
    Ok(())
}

pub(crate) fn locked(db: &Path) -> bool {
    // Anything but a clear "no such file" counts as locked.
    !matches!(beside(db, LOCKED).symlink_metadata(), Err(error) if error.kind() == ErrorKind::NotFound)
}

pub(crate) fn lock(db: &Path) -> Result<()> {
    private(OpenOptions::new().write(true).create(true).truncate(false))
        .open(beside(db, LOCKED))
        .context("Cannot lock the Vault")?;
    Ok(())
}

pub(crate) fn unlock(db: &Path) -> Result<()> {
    remove(&beside(db, LOCKED))
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

pub(crate) fn enable(db: &Path, key: &Key) -> Result<()> {
    let id = u64::from_be_bytes(random::<8>()?);
    let temporary = beside(db, &format!("{KEY}.{id:016x}"));
    let result = (|| -> Result<()> {
        let mut file = private(OpenOptions::new().write(true).create_new(true)).open(&temporary)?;
        file.write_all(key.as_ref())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, beside(db, KEY))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result?;
    unlock(db)
}

pub(crate) fn disable(db: &Path) -> Result<()> {
    remove(&beside(db, KEY)).context("Cannot delete the key of the automatic unlock")?;
    unlock(db)
}

pub(crate) fn key(db: &Path) -> Result<Key> {
    ensure!(!locked(db), "Vault locked; use /vault locally");
    let mut file = private(OpenOptions::new().read(true))
        .open(beside(db, KEY))
        .context("Vault locked; use /vault locally")?;
    let meta = file.metadata()?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid takes no arguments and has no failure case.
        let user = unsafe { libc::geteuid() };
        ensure!(
            meta.mode() & 0o077 == 0 && meta.uid() == user,
            "The Vault key file must be private (0600)"
        );
    }
    ensure!(meta.is_file() && meta.len() == 32, "Invalid Vault key file");
    let mut key = Key::default();
    file.read_exact(key.as_mut())?;
    Ok(key)
}

#[cfg(test)]
pub(crate) fn leave_for_test(db: &Path) {
    JOINED.lock().unwrap().remove(db);
}
