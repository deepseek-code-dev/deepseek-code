//! Anchor all mutations, including lock cleanup, to an open directory. Never
//! follow an untrusted component when the workspace changes during a save.
use super::SavedPlan;
use anyhow::{ensure, Context, Result};
use rustix::fs::{self, AtFlags, FileType, FlockOperation, Mode, OFlags};
use rustix::io::Errno;
use std::{ffi::OsStr, fs::File, io::Write, os::fd::OwnedFd};

fn parent(plan: &SavedPlan, create: bool) -> Result<OwnedFd> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
    let mut dir = fs::open(&plan.workspace, flags, Mode::empty())?;
    let path = plan
        .relative
        .parent()
        .context("Missing Node script parent")?;
    for part in std::iter::once(OsStr::new("temp")).chain(path.iter()) {
        if create {
            match fs::mkdirat(&dir, part, Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(e) => return Err(e).context("Cannot create Node script directory"),
            }
        }
        dir = fs::openat(&dir, part, flags, Mode::empty()).with_context(|| {
            format!("Cannot open Node script directory {part:?} without following links")
        })?;
    }
    Ok(dir)
}

fn same_file(a: &fs::Stat, b: &fs::Stat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

pub(super) struct SavedLock {
    dir: OwnedFd,
    name: String,
    file: OwnedFd,
}

impl SavedLock {
    pub(super) fn acquire(plan: &SavedPlan) -> Result<Self> {
        let dir = parent(plan, true)?;
        let name = format!(
            ".{}.dcl-node.lock",
            plan.relative.file_name().unwrap().to_string_lossy()
        );
        // Never read a pre-existing PID file. An advisory lock is released by
        // the kernel on exit; NONBLOCK also covers a pre-planted FIFO.
        let file = fs::openat(
            &dir,
            name.as_str(),
            OFlags::CREATE
                | OFlags::RDWR
                | OFlags::NOFOLLOW
                | OFlags::NONBLOCK
                | OFlags::CLOEXEC
                | OFlags::NOCTTY,
            Mode::RUSR | Mode::WUSR,
        )
        .context("Cannot reserve Node save target")?;
        let info = fs::fstat(&file)?;
        ensure!(
            FileType::from_raw_mode(info.st_mode) == FileType::RegularFile && info.st_nlink == 1,
            "Node save lock must be a regular file with one link"
        );
        fs::flock(&file, FlockOperation::NonBlockingLockExclusive).with_context(|| {
            format!(
                "Node save_name target is busy: {}. Retry after it finishes.",
                plan.relative.display()
            )
        })?;
        // A former owner could have unlinked this inode between open and flock.
        let lock = Self { dir, name, file };
        ensure!(
            lock.owns_entry(),
            "Node save_name target is busy; retry the save."
        );
        Ok(lock)
    }

    fn owns_entry(&self) -> bool {
        let entry = fs::statat(&self.dir, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW);
        matches!((entry, fs::fstat(&self.file)), (Ok(a), Ok(b)) if same_file(&a, &b))
    }

    pub(super) fn write_script(&self, plan: &SavedPlan, code: &str) -> Result<()> {
        let name = plan.relative.file_name().unwrap();
        let temp = format!(".dcl-node-{}.tmp", uuid::Uuid::new_v4());
        let fd = fs::openat(
            &self.dir,
            temp.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?;
        let mut file = File::from(fd);
        let result = (|| -> Result<()> {
            file.write_all(code.as_bytes())?;
            let current = parent(plan, false)?;
            ensure!(
                same_file(&fs::fstat(&current)?, &fs::fstat(&self.dir)?) && self.owns_entry(),
                "Node save_name directory or lock changed during save"
            );
            match fs::statat(&self.dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(info) => ensure!(
                    FileType::from_raw_mode(info.st_mode) == FileType::RegularFile,
                    "Node save_name target is not a regular file"
                ),
                Err(Errno::NOENT) => {}
                Err(e) => return Err(e.into()),
            }
            let entry = fs::statat(&self.dir, temp.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
            ensure!(
                same_file(&entry, &fs::fstat(&file)?),
                "Node staging file changed during save"
            );
            fs::renameat(&self.dir, temp.as_str(), &self.dir, name)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::unlinkat(&self.dir, temp.as_str(), AtFlags::empty());
        }
        result.with_context(|| format!("Cannot save Node script {}", plan.relative.display()))
    }
}

impl Drop for SavedLock {
    fn drop(&mut self) {
        if self.owns_entry() {
            let _ = fs::unlinkat(&self.dir, self.name.as_str(), AtFlags::empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs as disk, os::unix::fs::symlink, path::Path};

    #[test]
    fn replacement_keeps_the_previous_source_intact_for_open_readers() {
        use std::io::Read;

        let work = tempfile::tempdir().unwrap();
        let plan = super::super::plan_saved_target(work.path(), Path::new("run.cjs")).unwrap();
        let path = plan.root.join(&plan.relative);
        let old = "// old source\n".repeat(8192);
        let new = "console.log('new')\n";
        let lock = SavedLock::acquire(&plan).unwrap();
        lock.write_script(&plan, &old).unwrap();
        let mut reader = File::open(&path).unwrap();
        let mut seen = String::new();
        (&mut reader).take(100).read_to_string(&mut seen).unwrap();
        lock.write_script(&plan, new).unwrap();
        drop(lock);
        reader.read_to_string(&mut seen).unwrap();
        assert_eq!(seen, old);
        assert_eq!(disk::read_to_string(path).unwrap(), new);
        assert_eq!(disk::read_dir(plan.root).unwrap().count(), 1);
    }

    #[test]
    fn swapped_parent_cannot_redirect_the_save_or_lock_cleanup() {
        let work = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let plan = super::super::plan_saved_target(work.path(), Path::new("dir/test.js")).unwrap();
        let lock = SavedLock::acquire(&plan).unwrap();
        let victim = outside.path().join(".test.js.dcl-node.lock");
        disk::write(&victim, "untouched").unwrap();
        disk::rename(plan.root.join("dir"), plan.root.join("old")).unwrap();
        symlink(outside.path(), plan.root.join("dir")).unwrap();
        assert!(lock.write_script(&plan, "new").is_err());
        drop(lock);
        assert!(SavedLock::acquire(&plan).is_err());
        assert_eq!(disk::read_to_string(victim).unwrap(), "untouched");
        assert!(!outside.path().join("test.js").exists());
        assert_eq!(disk::read_dir(plan.root.join("old")).unwrap().count(), 0);
    }

    #[test]
    fn fifo_and_symlink_lock_entries_are_refused_without_reading_them() {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};

        let work = tempfile::tempdir().unwrap();
        let plan = super::super::plan_saved_target(work.path(), Path::new("test.js")).unwrap();
        disk::create_dir(&plan.root).unwrap();
        let path = plan.root.join(".test.js.dcl-node.lock");
        // rustix::fs::mkfifoat is unavailable on Apple platforms.
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: c_path is NUL-terminated and lives through the call.
        if unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
            panic!("mkfifo: {}", std::io::Error::last_os_error());
        }
        assert!(SavedLock::acquire(&plan).is_err());
        disk::remove_file(&path).unwrap();
        symlink("absent", &path).unwrap();
        assert!(SavedLock::acquire(&plan).is_err());
        assert!(!plan.root.join("absent").exists());
    }
}
