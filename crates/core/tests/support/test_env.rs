//! Give tests that override process-wide settings their own libtest process.
//! A lock between writers cannot protect unrelated threads spawning commands.
use std::path::{Path, PathBuf};
use std::process::Command;

/// Run just the current test with a private environment and temporary directory.
/// Only the child continues into the test body. The parent owns cleanup.
pub fn in_child(setup: impl FnOnce(&mut Command, &Path)) -> bool {
    const CHILD: &str = "DCL_ISOLATED_ENV_TEST";
    let thread = std::thread::current();
    let name = thread.name().expect("expected a named libtest thread");
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--nocapture"])
        .env(CHILD, name);
    setup(&mut command, dir.path());
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "{name} child ({}):\n{stdout}\n{stderr}",
        output.status
    );
    // Preserve diagnostics such as missing-interpreter skips under --nocapture.
    eprint!("{stderr}");
    false
}

pub fn temp_dir(key: &str) -> Option<PathBuf> {
    in_child(|command, dir| {
        command.env(key, dir);
    })
    .then(|| PathBuf::from(std::env::var_os(key).unwrap()))
}
