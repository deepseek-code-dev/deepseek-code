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

pub(super) fn verify(socket: &UnixStream) -> Result<i32> {
    let (uid, pid) = credentials(socket)?;
    // SAFETY: geteuid takes no arguments and cannot fail.
    ensure!(uid == unsafe { libc::geteuid() } && pid > 0);
    verify_executable(pid)?;
    Ok(pid)
}

pub(super) fn verify_executable(pid: i32) -> Result<()> {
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

#[cfg(target_os = "linux")]
fn sshd(status: &str) -> bool {
    let name = status.lines().find_map(|line| line.strip_prefix("Name:"));
    matches!(name.map(str::trim), Some("sshd" | "sshd-session"))
}

#[cfg(target_os = "linux")]
fn root_sshd(status: &str) -> bool {
    let uid = status.lines().find_map(|line| line.strip_prefix("Uid:"));
    sshd(status) && uid.is_some_and(|uids| uids.split_whitespace().eq(["0"; 4]))
}

fn ancestor(pid: i32) -> Result<PathBuf> {
    let path = executable(pid)?.canonicalize();
    // Linux can deny readlink on both the privileged monitor and its session child.
    // Never trust a user-controlled process name alone, or stop walking at sshd.
    #[cfg(target_os = "linux")]
    if path.is_err() {
        let read = |id: i32| fs::read_to_string(format!("/proc/{id}/status"));
        let status = read(pid)?;
        if root_sshd(&status) || (sshd(&status) && root_sshd(&read(parent(pid)?)?)) {
            return Ok("sshd".into());
        }
    }
    Ok(path?)
}

fn allows_sharing(tty: [bool; 3], setting: Option<&std::ffi::OsStr>) -> bool {
    tty == [true; 3] && setting != Some(std::ffi::OsStr::new("0"))
}

fn nested(this: &std::path::Path, path: &std::path::Path) -> bool {
    path == this || path.file_name().is_some_and(|name| name == "dcl")
}

/// A nested CLI launched by a tool can have a fresh PTY and a clean environment.
pub fn top_level_terminal() -> bool {
    use std::io::IsTerminal;
    if !allows_sharing(
        [
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
            std::io::stderr().is_terminal(),
        ],
        std::env::var_os("DEEPSEEK_CODE_VAULT_SHARE").as_deref(),
    ) {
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
            ensure!(!nested(&this, &ancestor(pid)?));
        }
        anyhow::bail!("Cannot establish terminal ancestry")
    }
    check().is_ok()
}

#[test]
fn ssh_interactive_only_and_no_nested_cli() {
    use std::path::Path;
    assert!(allows_sharing([true; 3], None));
    assert!(!allows_sharing([true; 3], Some("0".as_ref())));
    for i in 0..3 {
        let mut tty = [true; 3];
        tty[i] = false;
        assert!(!allows_sharing(tty, None));
    }
    let this = Path::new("/bin/renamed-cli");
    assert!(!nested(this, Path::new("/usr/sbin/sshd")));
    assert!(!nested(this, Path::new("/usr/libexec/sshd-session")));
    assert!(nested(this, Path::new("/usr/local/bin/dcl")));
    assert!(nested(this, this));
}

#[cfg(target_os = "linux")]
#[test]
fn inaccessible_ssh_monitor_requires_root() {
    assert!(root_sshd("Name:\tsshd-session\nUid:\t0\t0\t0\t0\n"));
    assert!(!root_sshd("Name:\tsshd\nUid:\t1000\t1000\t1000\t1000\n"));
    assert!(!root_sshd("Name:\tdcl\nUid:\t0\t0\t0\t0\n"));
}
