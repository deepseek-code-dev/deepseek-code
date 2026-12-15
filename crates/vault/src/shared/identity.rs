#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::{ensure, Result};
use std::{
    fs,
    os::unix::{fs::MetadataExt, io::AsRawFd, net::UnixStream},
    path::PathBuf,
};

#[cfg(target_os = "linux")]
fn credentials(socket: &UnixStream) -> Result<(u32, i32)> {
    let mut peer = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = size_of_val(&peer) as libc::socklen_t;
    // SAFETY: the kernel writes at most `size` bytes to the supplied ucred.
    let result = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut peer as *mut libc::ucred).cast(),
            &mut size,
        )
    };
    ensure!(result == 0 && size as usize == size_of_val(&peer));
    Ok((peer.uid, peer.pid))
}

#[cfg(target_os = "macos")]
fn credentials(socket: &UnixStream) -> Result<(u32, i32)> {
    let (mut uid, mut gid, mut pid) = (0, 0, 0);
    let mut size = size_of_val(&pid) as libc::socklen_t;
    // SAFETY: all output pointers refer to initialized values of the required types.
    unsafe {
        ensure!(libc::getpeereid(socket.as_raw_fd(), &mut uid, &mut gid) == 0);
        ensure!(
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut size
            ) == 0
        );
    }
    ensure!(size as usize == size_of_val(&pid));
    Ok((uid, pid))
}

#[cfg(target_os = "macos")]
fn executable(pid: i32) -> Result<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut bytes = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the size passed to proc_pidpath is the size of the output buffer.
    let n = unsafe { libc::proc_pidpath(pid, bytes.as_mut_ptr().cast(), bytes.len() as u32) };
    ensure!(n > 0);
    Ok(std::ffi::OsStr::from_bytes(&bytes[..n as usize]).into())
}

#[cfg(target_os = "linux")]
fn executable(pid: i32) -> Result<PathBuf> {
    Ok(format!("/proc/{pid}/exe").into())
}

pub(super) fn verify(socket: &UnixStream) -> Result<()> {
    let (uid, pid) = credentials(socket)?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    ensure!(uid == unsafe { libc::geteuid() } && pid > 0);
    let peer = fs::metadata(executable(pid)?)?;
    let this = fs::metadata(std::env::current_exe()?)?;
    ensure!(peer.dev() == this.dev() && peer.ino() == this.ino());
    Ok(())
}

#[cfg(target_os = "macos")]
fn parent(pid: i32) -> Result<i32> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of_val(&info) as i32;
    // SAFETY: only access the struct after a full successful kernel write.
    unsafe {
        ensure!(
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size
            ) == size
        );
        Ok(info.assume_init().pbi_ppid as i32)
    }
}

#[cfg(target_os = "linux")]
fn parent(pid: i32) -> Result<i32> {
    let status = fs::read_to_string(format!("/proc/{pid}/status"))?;
    Ok(status
        .lines()
        .find_map(|s| s.strip_prefix("PPid:"))
        .context("Missing process parent")?
        .trim()
        .parse()?)
}

/// A nested CLI launched by a tool can have a fresh PTY and a clean environment.
pub fn top_level_terminal() -> bool {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal()
        || !std::io::stdout().is_terminal()
        || !std::io::stderr().is_terminal()
        || ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
            .iter()
            .any(|k| std::env::var_os(k).is_some())
    {
        return false;
    }
    fn check() -> Result<()> {
        let this = std::env::current_exe()?;
        let mut pid = std::process::id() as i32;
        for _ in 0..64 {
            pid = parent(pid)?;
            if pid <= 1 {
                return Ok(());
            }
            let path = executable(pid)?.canonicalize()?;
            ensure!(
                path != this
                    && !matches!(
                        path.file_name().and_then(|s| s.to_str()),
                        Some("dcl" | "sshd" | "sshd-session")
                    )
            );
        }
        anyhow::bail!("Cannot establish terminal ancestry")
    }
    check().is_ok()
}
