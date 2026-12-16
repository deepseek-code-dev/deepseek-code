//! Persist intent before bootout. File identities, not a last-written phase,
//! distinguish both sides of each rename even if the process dies between them.
use super::*;
use agent::Target;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use tempfile::{NamedTempFile, TempDir};

pub(super) type Id = (u64, u64);
const PREFIX: &str = ".dcl-cua-";

pub(super) fn id(path: &Path) -> Result<Option<Id>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(!meta.is_symlink(), "refusing symlink: {}", path.display());
            Ok(Some((meta.dev(), meta.ino())))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn stage(live: &Path) -> Result<TempDir> {
    Ok(tempfile::Builder::new()
        .prefix(PREFIX)
        .tempdir_in(live.parent().unwrap())?)
}

fn move_exclusive(from: &Path, to: &Path) -> Result<()> {
    let src = CString::new(from.as_os_str().as_bytes())?;
    let dst = CString::new(to.as_os_str().as_bytes())?;
    // Both strings live through the call. Unlike rename(), never overwrite an
    // unexpected file that appeared after the identity check.
    if unsafe { libc::renamex_np(src.as_ptr(), dst.as_ptr(), libc::RENAME_EXCL) } != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("cannot move {} to {}", from.display(), to.display()));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Slot {
    dir: PathBuf,
    dir_id: Id,
    candidate: Id,
    restored: Option<Id>,
}

impl Slot {
    fn new(dir: &TempDir, name: &str) -> Result<Self> {
        Ok(Self {
            dir: dir.path().to_owned(),
            dir_id: id(dir.path())?.context("missing staging directory")?,
            candidate: id(&dir.path().join(name))?.context("missing candidate")?,
            restored: None,
        })
    }

    fn validate(&self, live: &Path) -> Result<()> {
        ensure!(
            self.dir.parent() == live.parent()
                && self
                    .dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(PREFIX))
                && id(&self.dir)? == Some(self.dir_id),
            "staging directory changed: {}",
            self.dir.display()
        );
        Ok(())
    }

    fn switch(&self, live: &Path, name: &str, old: Option<Id>) -> Result<()> {
        self.validate(live)?;
        let candidate = self.dir.join(name);
        ensure!(
            id(live)? == old && id(&candidate)? == Some(self.candidate),
            "Helper files changed before activation"
        );
        if old.is_some() {
            move_exclusive(live, &self.dir.join("previous"))?;
        }
        move_exclusive(&candidate, live)
    }

    fn is_original(&self, current: Option<Id>, old: Option<Id>) -> bool {
        current == old || (current.is_some() && current == self.restored)
    }

    // Keep the original at `previous` until the old job has actually recovered.
    // Stage a clone (or a metadata-preserving copy on non-APFS volumes), recording
    // its identity before publishing it, so re-entry can recognize either state.
    fn restore(&mut self, live: &Path, name: &str, old: Option<Id>) -> Result<Option<TempDir>> {
        let current = id(live)?;
        if self.is_original(current, old) {
            return Ok(None);
        }
        ensure!(
            current.is_none() || current == Some(self.candidate),
            "foreign file at {}",
            live.display()
        );
        let backup = self.dir.join("previous");
        ensure!(
            id(&backup)? == old,
            "missing or replaced backup at {}",
            backup.display()
        );
        if current == Some(self.candidate) {
            move_exclusive(live, &self.dir.join(name))?;
        }
        if old.is_none() {
            return Ok(None);
        }
        let temp = tempfile::tempdir_in(&self.dir)?;
        let copy = temp.path().join("copy");
        let src = CString::new(backup.as_os_str().as_bytes())?;
        let dst = CString::new(copy.as_os_str().as_bytes())?;
        let flags = libc::COPYFILE_DATA
            | libc::COPYFILE_METADATA
            | libc::COPYFILE_RECURSIVE
            | libc::COPYFILE_CLONE
            | libc::COPYFILE_NOFOLLOW
            | libc::COPYFILE_EXCL;
        // Both C strings live through the call; null requests temporary copy state.
        if unsafe { libc::copyfile(src.as_ptr(), dst.as_ptr(), std::ptr::null_mut(), flags) } != 0 {
            return Err(std::io::Error::last_os_error()).context("cannot copy Helper backup");
        }
        self.restored = Some(id(&copy)?.context("missing restored copy")?);
        Ok(Some(temp))
    }

    fn cleanup(&self, live: &Path, name: &str, old: Option<Id>) -> Result<()> {
        self.validate(live)?;
        for (entry, expected) in [(name, Some(self.candidate)), ("previous", old)] {
            let path = self.dir.join(entry);
            if let Some(actual) = id(&path)? {
                ensure!(Some(actual) == expected, "staging entry changed");
                if name == APP {
                    fs::remove_dir_all(path)?;
                } else {
                    fs::remove_file(path)?;
                }
            }
        }
        // Never recursively delete unrecognized files that appeared after a crash.
        Ok(fs::remove_dir(&self.dir)?)
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Transaction {
    socket: PathBuf,
    old: Target,
    app: Slot,
    agent: Slot,
    retiring: Target,
}

impl Transaction {
    fn save(&self, paths: &Paths, first: bool) -> Result<()> {
        let mut file = NamedTempFile::new_in(paths.journal.parent().unwrap())?;
        serde_json::to_writer(&mut file, self)?;
        file.as_file().sync_all()?;
        if first {
            file.persist_noclobber(&paths.journal)?;
        } else {
            file.persist(&paths.journal)?;
        }
        Ok(())
    }

    pub(super) fn activate(&self, paths: &Paths) -> Result<()> {
        self.app.switch(&paths.app, APP, self.old.app)?;
        self.agent
            .switch(&paths.plist, "agent.plist", self.old.plist)
    }

    pub(super) fn finish(&self, paths: &Paths) -> Result<()> {
        fs::remove_file(&paths.journal).with_context(|| {
            format!(
                "cannot finalize {}; recovery required",
                paths.journal.display()
            )
        })?;
        for (slot, live, name, old) in [
            (&self.app, &paths.app, APP, self.old.app),
            (&self.agent, &paths.plist, "agent.plist", self.old.plist),
        ] {
            if slot.cleanup(live, name, old).is_err() {
                eprintln!("Retained Helper staging directory: {}", slot.dir.display());
            }
        }
        Ok(())
    }
}

impl Paths {
    pub(super) fn begin(&self, old: Target, app: TempDir, agent: TempDir) -> Result<Transaction> {
        let tx = Transaction {
            socket: self.socket.clone(),
            old,
            retiring: old,
            app: Slot::new(&app, APP)?,
            agent: Slot::new(&agent, "agent.plist")?,
        };
        tx.save(self, true)?;
        let _ = app.keep();
        let _ = agent.keep();
        Ok(tx)
    }

    pub(super) async fn recover(&self, sys: &impl System) -> Result<()> {
        let mut tx: Transaction = serde_json::from_reader(File::open(&self.journal)?)
            .with_context(|| format!("invalid recovery record {}", self.journal.display()))?;
        ensure!(
            tx.socket == self.socket,
            "pending recovery for another socket; use the original data directory ({})",
            self.journal.display()
        );
        let result = self.rollback(sys, &mut tx).await;
        result.with_context(|| format!(
            "Helper recovery incomplete. Retained {}. Original App/plist at {} and {} or in {}/previous and {}/previous",
            self.journal.display(), self.app.display(), self.plist.display(), tx.app.dir.display(), tx.agent.dir.display()))?;
        tx.finish(self)
    }

    async fn rollback(&self, sys: &impl System, tx: &mut Transaction) -> Result<()> {
        tx.app.validate(&self.app)?;
        tx.agent.validate(&self.plist)?;
        let app = id(&self.app)?;
        let plist = id(&self.plist)?;
        let service = self.service(sys).await?;
        let old = tx.old;
        if service.loaded
            && tx.app.is_original(app, old.app)
            && tx.agent.is_original(plist, old.plist)
            && old.service.loaded
        {
            // Bootout failed, or an earlier rollback already put the old job back.
            self.wait_ready(sys, old.service.pid.is_some()).await?;
            return Ok(());
        }
        if service.loaded {
            ensure!(
                app == Some(tx.app.candidate) && plist == Some(tx.agent.candidate),
                "unexpected loaded service during recovery"
            );
            tx.retiring = Target {
                service,
                socket: self.socket_id()?,
                app,
                plist,
            };
            tx.save(self, false)?;
            self.unload(sys, &tx.retiring).await?;
        } else {
            self.wait_for_exit(sys, tx.retiring.service.pid, tx.retiring.socket)
                .await?;
        }
        let app = tx.app.restore(&self.app, APP, old.app)?;
        let agent = tx.agent.restore(&self.plist, "agent.plist", old.plist)?;
        if app.is_some() || agent.is_some() {
            tx.save(self, false)?;
            for (copy, live) in [(app, &self.app), (agent, &self.plist)] {
                if let Some(dir) = copy {
                    move_exclusive(&dir.path().join("copy"), live)?;
                }
            }
        }
        if old.service.loaded {
            self.bootstrap(sys, old.service.pid.is_some()).await?;
        }
        Ok(())
    }
}
