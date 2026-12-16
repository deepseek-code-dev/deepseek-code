//! Private dcl role. The inherited socket is used exactly once, never for
//! normal requests. No key material goes in argv, the environment or a file.
use super::{endpoint, identity, receive, send, serve, Peer};
use crate::{storage::Key, Vault};
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsStr,
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, io::AsFd, net::UnixStream},
    path::Path,
    process::{Command, ExitCode, Stdio},
    time::Duration,
};

const ROLE: &str = "--internal-vault-agent";

pub fn run_agent_from_args() -> Option<ExitCode> {
    if !std::env::args_os().skip(1).eq([ROLE]) {
        return None;
    }
    Some(match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    })
}

fn timeout(stream: &UnixStream) -> Result<()> {
    let limit = Some(Duration::from_secs(5));
    stream.set_read_timeout(limit)?;
    stream.set_write_timeout(limit)?;
    Ok(())
}

pub(super) fn run() -> Result<()> {
    let mut bootstrap = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    timeout(&bootstrap)?;
    let no_core = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: these calls affect only this freshly exec'd process; no_core is valid.
    let parent = unsafe {
        ensure!(libc::setsid() != -1);
        ensure!(libc::setrlimit(libc::RLIMIT_CORE, &no_core) == 0);
        libc::getppid()
    };
    ensure!(parent > 1);
    identity::verify_executable(parent)?;
    bootstrap.write_all(&[1])?;
    let path = receive(&mut bootstrap, 8192)?;
    let db = Path::new(OsStr::from_bytes(&path));
    let root = db
        .parent()
        .and_then(Path::parent)
        .context("Invalid Vault path")?;
    ensure!(db == root.join("vault/credentials.db") && root.canonicalize()? == root);
    let vault = Vault::open(root)?;
    let mut key = Key::default();
    bootstrap.read_exact(key.as_mut())?;
    vault.accept_agent_key(key)?;
    serve(db, vault, parent, bootstrap)
}

pub(crate) fn start(db: &Path, key: Key) -> Result<Peer> {
    let (mut bootstrap, input) = UnixStream::pair()?;
    timeout(&bootstrap)?;
    let mut command = Command::new(std::env::current_exe()?);
    command.env_clear().current_dir("/");
    #[cfg(not(test))]
    command.arg(ROLE);
    #[cfg(test)]
    command
        .args(["--exact", "shared::tests::vault_agent_handoff"])
        .env("DCL_TEST_VAULT_AGENT", "1");
    let mut child = command
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(input)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    drop(command);
    let result = (|| -> Result<Peer> {
        let mut ready = [0];
        bootstrap.read_exact(&mut ready)?;
        ensure!(ready == [1]);
        identity::verify_executable(child.id() as i32)?;
        send(&mut bootstrap, db.as_os_str().as_bytes())?;
        bootstrap.write_all(key.as_ref())?;
        drop(key);
        let mut id = [0; 16];
        bootstrap.read_exact(&mut id)?;
        Ok(Peer {
            db: db.into(),
            socket: endpoint(id),
            can_manage: true,
        })
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    } else {
        // Reap on explicit lock while this REPL is still running. The agent
        // has its own session and is reparented if the REPL exits first.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    result.context("Cannot start Vault agent; unlock again with /vault")
}
