//! Explicit probes only. Loading a tool and inspecting PATH never execute a
//! workspace's configured server.
use crate::{process::ProcessTree, stderr::Stderr};
use anyhow::{bail, Context, Result};
use std::{path::Path, process::Stdio, time::Duration};

pub(crate) async fn rust_version(path: &Path, workspace: &Path) -> Result<()> {
    if !path.is_absolute() {
        bail!("Cannot probe a relative rust-analyzer path");
    }
    let mut command = tokio::process::Command::new(path);
    command
        .arg("--version")
        .current_dir(workspace)
        .env("RUSTUP_AUTO_INSTALL", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let mut child = command
        .spawn()
        .context("Cannot run rust-analyzer --version")?;
    let _tree = ProcessTree::new(child.id().context("Missing probe PID")?)?;
    let mut stderr = Stderr::drain(child.stderr.take().context("Missing probe stderr")?);
    let status = tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .context("rust-analyzer --version timed out")??;
    if !status.success() {
        let detail = stderr
            .detail()
            .await
            .unwrap_or("Check `rustup which rust-analyzer`.");
        bail!("rust-analyzer --version failed ({status}): {detail}");
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[tokio::test]
    async fn rustup_shim_is_not_ready_and_stderr_is_bounded_and_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rust-analyzer");
        fs::write(&path, "#!/bin/sh\necho 'unknown binary rust-analyzer private-marker' >&2\nhead -c 1000000 /dev/zero >&2\nexit 1\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let err = rust_version(&path, dir.path())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("rustup component add rust-analyzer"), "{err}");
        assert!(!err.contains("private-marker") && err.len() < 300);
        fs::write(&path, "#!/bin/sh\ntest \"$1\" = --version\n").unwrap();
        rust_version(&path, dir.path()).await.unwrap();
    }
}
