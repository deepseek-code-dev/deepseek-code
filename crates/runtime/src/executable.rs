//! Re-entering the host (normally `dcl`). Only the installation path belongs
//! in durable records. Resolve private roles at *each* exec, including the
//! second hop from a detached supervisor to its worker.
use std::{
    io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub const START_ERROR: &str = "Cannot start dcl. If dcl was updated or removed, restore it if necessary and restart the host program";

#[cfg(any(target_os = "linux", target_os = "android"))]
const RUNNING_IMAGE: &str = "/proc/self/exe";

pub fn start_error(error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{START_ERROR}: {error}"))
}

/// Mach-O UUID of the image the kernel loaded, even after unlink. This needs
/// no new IPC capability from the pre-update engine.
#[cfg(target_os = "macos")]
pub(crate) fn loaded_build(pid: u32) -> io::Result<[u8; 16]> {
    let pid = i32::try_from(pid)
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| io::Error::other("Missing process ID"))?;
    let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v0>::uninit();
    // libproc takes the address of a buffer of the selected flavor.
    if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, usage.as_mut_ptr().cast()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let uuid = unsafe { usage.assume_init() }.ri_uuid;
    if uuid == [0; 16] {
        return Err(io::Error::other("Process has no Mach-O build UUID"));
    }
    Ok(uuid)
}

/// Pin the actual image, even when an atomic update unlinked the old file.
#[cfg(target_os = "linux")]
pub(crate) struct LoadedBuild(std::fs::File);

#[cfg(target_os = "linux")]
pub(crate) fn loaded_build(pid: u32) -> io::Result<LoadedBuild> {
    std::fs::File::open(format!("/proc/{pid}/exe")).map(LoadedBuild)
}

#[cfg(target_os = "linux")]
impl LoadedBuild {
    pub(crate) fn matches(&self, other: &Self) -> io::Result<bool> {
        use std::os::unix::fs::{FileExt, MetadataExt};

        let a = self.0.metadata()?;
        let b = other.0.metadata()?;
        if (a.dev(), a.ino()) == (b.dev(), b.ino()) {
            return Ok(true);
        }
        if a.len() != b.len() {
            return Ok(false);
        }
        // Reinstalling identical bytes must not discard a healthy worker.
        let mut left = vec![0; 64 * 1024];
        let mut right = vec![0; left.len()];
        let mut offset = 0;
        while offset < a.len() {
            let n = (a.len() - offset).min(left.len() as u64) as usize;
            self.0.read_exact_at(&mut left[..n], offset)?;
            other.0.read_exact_at(&mut right[..n], offset)?;
            if left[..n] != right[..n] {
                return Ok(false);
            }
            offset += n as u64;
        }
        Ok(true)
    }
}

/// Capture the OS launch path before the CLI starts serving requests. On
/// macOS and Windows use that name even if the updater moves the old image
/// aside. Never search PATH or guess a backup filename on a failed exec.
/// Cache the name, not its existence: a later install can repair a failed turn.
pub fn installed() -> io::Result<PathBuf> {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    if let Some(path) = PATH.get() {
        return Ok(path.clone());
    }
    let path = std::env::current_exe().map_err(start_error)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let path = installation_path(path).map_err(start_error)?;
    Ok(PATH.get_or_init(|| path).clone())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn installation_path(path: PathBuf) -> io::Result<PathBuf> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    // A child entered via /proc/self/exe can start with the image *already*
    // unlinked. Work on bytes; don't corrupt a non-UTF-8 installation path.
    const DELETED: &[u8] = b" (deleted)";
    let Some(name) = path.as_os_str().as_bytes().strip_suffix(DELETED) else {
        return Ok(path);
    };
    // Don't redirect a real executable literally named "... (deleted)" to a
    // different program or publish an ambiguous name as the installation.
    if path.exists() || name.ends_with(DELETED) || name.ends_with(b"/") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "ambiguous executable name",
        ));
    }
    Ok(OsStr::from_bytes(name).into())
}

/// Direct exec of a role that shares private IPC, flags or environment with
/// its parent. Linux keeps the inode executable even after unlink. Elsewhere
/// there is no procfs image link; use the original install location.
pub fn private() -> io::Result<PathBuf> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    return Ok(RUNNING_IMAGE.into());
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    installed()
}

/// A worker may also be supplied by Desktop or an explicit launcher. Only
/// substitute the running image when the record names this very host.
pub(crate) fn private_for(executable: &Path) -> &Path {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if installed().as_deref().ok() == Some(executable) {
        return Path::new(RUNNING_IMAGE);
    }
    executable
}

/// ssh starts the helper, so `/proc/self` there would refer to ssh, not us.
pub(crate) fn askpass() -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    return Ok(format!("/proc/{}/exe", std::process::id()).into());
    #[cfg(not(target_os = "linux"))]
    installed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_launch_preserves_external_executables() {
        let explicit = Path::new("other-host/dcl");
        assert_eq!(private_for(explicit), explicit);
        assert_eq!(private_for(&installed().unwrap()), private().unwrap());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn loaded_build_is_the_process_image_not_the_install_name() {
        use std::io::{Read, Write};
        let mut child = std::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // On Linux spawn can return just before the kernel swaps the image. An
        // answer proves that cat itself is running.
        child.stdin.as_mut().unwrap().write_all(b"x").unwrap();
        child.stdout.as_mut().unwrap().read_exact(&mut [0]).unwrap();
        let child_image = loaded_build(child.id());
        drop(child.stdin.take());
        child.wait().unwrap();
        let own_image = loaded_build(std::process::id()).unwrap();
        let again = loaded_build(std::process::id()).unwrap();
        #[cfg(target_os = "macos")]
        {
            assert_ne!(child_image.unwrap(), own_image);
            assert_eq!(again, own_image);
        }
        #[cfg(target_os = "linux")]
        {
            assert!(!own_image.matches(&child_image.unwrap()).unwrap());
            assert!(own_image.matches(&again).unwrap());
        }
        assert!(loaded_build(0).is_err());
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn deleted_marker_is_terminal_and_byte_preserving() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let root = tempfile::tempdir().unwrap();
        let name = root.path().join(OsStr::from_bytes(b"\xff (deleted)/dcl"));
        let mut deleted = name.clone().into_os_string();
        deleted.push(" (deleted)");
        assert_eq!(installation_path(deleted.into()).unwrap(), name);
        assert_eq!(installation_path(name.clone()).unwrap(), name);
        let literal = root.path().join("dcl (deleted)");
        std::fs::write(&literal, []).unwrap();
        assert!(installation_path(literal).is_err());
        assert!(installation_path(root.path().join("dcl (deleted) (deleted)")).is_err());
    }
}
