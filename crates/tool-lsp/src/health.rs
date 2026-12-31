//! Explicit probes only. Loading a tool and inspecting PATH never execute a
//! workspace's configured server.
use crate::{
    process::ProcessTree,
    stderr::{Diagnostic, Stderr},
};
use anyhow::{bail, Context, Result};
use std::{path::Path, process::Stdio, time::Duration};

pub(crate) async fn rust_version(path: &Path, workspace: &Path) -> Result<()> {
    let rustup = deepseek_code_foundation::executable::find_on_path("rustup");
    rust_health(path, workspace, rustup.as_deref()).await
}

async fn rust_health(path: &Path, workspace: &Path, rustup: Option<&Path>) -> Result<()> {
    // A standalone executable can work even when rustup lacks the component.
    // Only diagnose the active toolchain if the selected executable fails.
    let Err(error) = probe(path, workspace, &["--version"]).await else {
        return Ok(());
    };
    let hint = match rustup {
        Some(path)
            if probe(path, workspace, &["which", "rust-analyzer"])
                .await
                .is_ok() =>
        {
            bail!("rustup found rust-analyzer; check which executable comes first on PATH.");
        }
        _ if matches!(
            error.downcast_ref::<Diagnostic>(),
            Some(Diagnostic::MissingRustAnalyzer(_))
        ) =>
        {
            return Err(error)
        }
        Some(_) => "`rustup which rust-analyzer` failed; check the active toolchain.",
        None => "rustup was not found on PATH.",
    };
    bail!("rust-analyzer --version failed: {error} ({hint})")
}

async fn probe(path: &Path, workspace: &Path, args: &[&str]) -> Result<()> {
    if !path.is_absolute() {
        bail!("Cannot probe a relative executable path");
    }
    let mut command = tokio::process::Command::new(path);
    command
        .args(args)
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
    let mut child = command.spawn().context("Cannot run probe")?;
    let _tree = ProcessTree::new(child.id().context("Missing probe PID")?)?;
    let mut stderr = Stderr::drain(child.stderr.take().context("Missing probe stderr")?);
    let status = tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .context("Probe timed out")??;
    if !status.success() {
        let detail = stderr
            .detail()
            .await
            .unwrap_or(Diagnostic::Other("No diagnostic output"));
        if matches!(detail, Diagnostic::MissingRustAnalyzer(_)) {
            return Err(detail.into());
        }
        bail!("{status}: {detail}");
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{io::Write, process::Command};

    /// Another process writes the file: a server started by a parallel test
    /// could inherit our open handle, and Linux refuses to run a file that is
    /// open for writing (ETXTBSY).
    fn script(path: &Path, text: &str) {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "cat > \"$0\" && chmod 700 \"$0\""])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[tokio::test]
    async fn rustup_which_diagnoses_shadowing_without_rejecting_standalone_servers() {
        let dir = tempfile::tempdir().unwrap();
        let analyzer = dir.path().join("rust-analyzer");
        let rustup = dir.path().join("rustup");
        script(
            &analyzer,
            "#!/bin/sh\necho 'unknown binary rust-analyzer' >&2\nexit 1\n",
        );
        script(
            &rustup,
            "#!/bin/sh\ntest \"$*\" = 'which rust-analyzer' && test \"$RUSTUP_AUTO_INSTALL\" = 0\n",
        );
        let error = rust_health(&analyzer, dir.path(), Some(&rustup))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("first on PATH"));
        assert!(!error.to_string().contains("lsp install"));
        script(&rustup, "#!/bin/sh\nexit 1\n");
        script(&analyzer, "#!/bin/sh\ntest \"$1\" = --version\n");
        rust_health(&analyzer, dir.path(), Some(&rustup))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn rustup_shim_is_not_ready_and_stderr_is_bounded_and_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rust-analyzer");
        script(&path, "#!/bin/sh\necho 'unknown binary rust-analyzer private-marker' >&2\nhead -c 1000000 /dev/zero >&2\nexit 1\n");
        let err = rust_health(&path, dir.path(), None)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(err, crate::servers::RUST_ANALYZER_MISSING);
        assert!(!err.contains("private-marker") && err.len() < 300);
        script(&path, "#!/bin/sh\ntest \"$1\" = --version\n");
        rust_version(&path, dir.path()).await.unwrap();
    }
}
