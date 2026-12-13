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
