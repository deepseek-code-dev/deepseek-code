//! Calls to the same host in quick succession share one login, through the
//! client's own connection sharing. The first call starts a client that only
//! holds the connection; it ends by itself when no command has used it for a while.
use super::*;

/// How the next command reaches the host.
pub(super) enum Login {
    /// Options for the client, and what logging in printed.
    Ready {
        control: Vec<String>,
        notice: String,
    },
    /// The host refused the login or could not be reached.
    Failed(Value),
}

fn direct() -> Login {
    Login::Ready {
        control: ["-o", "ControlMaster=no", "-o", "ControlPath=none"]
            .map(str::to_owned)
            .into(),
        notice: String::new(),
    }
}

#[cfg(not(unix))]
pub(super) async fn connect(_: &Path, _: &Profile, _: bool, _: u64) -> Result<Login> {
    Ok(direct())
}

#[cfg(unix)]
pub(super) async fn connect(
    ssh: &Path,
    profile: &Profile,
    fresh: bool,
    timeout_ms: u64,
) -> Result<Login> {
    match socket(&std::env::temp_dir(), profile) {
        Some(socket) if !fresh => connect_at(ssh, profile, &socket, timeout_ms).await,
        _ => Ok(direct()),
    }
}

#[cfg(unix)]
const IDLE_SECONDS: u32 = 120;
/// The client adds a temporary suffix, and a socket path has about 104 bytes.
#[cfg(unix)]
const MAX_PATH: usize = 84;

/// The socket for this login in a directory only this user can enter.
#[cfg(unix)]
fn socket(base: &Path, profile: &Profile) -> Option<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    // SAFETY: geteuid takes no arguments and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let dir = base.join(format!("dcl-ssh-{uid}"));
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return None;
    }
    // A connection saved again, perhaps with another password, logs in again.
    // The password itself is left out: a file name must not help to guess it.
    let login = json!([
        profile.name,
        profile.updated_at,
        profile.host,
        profile.port,
        profile.username,
        profile.identity_file
    ]);
    let digest = Sha256::digest(login.to_string());
    let name: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let path = dir.join(name);
    let text = path.to_str()?;
    // `%` starts a placeholder of the client.
    (text.len() <= MAX_PATH && !text.contains(['%', ' ', '"'])).then_some(path)
}

/// Closing the file is not enough: a process started at that moment holds a
/// copy of it, and with it the lock, until it runs its program.
#[cfg(unix)]
struct Unlock(std::fs::File);

#[cfg(unix)]
impl Drop for Unlock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

#[cfg(unix)]
async fn connect_at(
    ssh: &Path,
    profile: &Profile,
    socket: &Path,
    timeout_ms: u64,
) -> Result<Login> {
    // Parallel calls wait for the first one's login instead of each making one.
    static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let path = format!("ControlPath={}", socket.display());
    let ready = |notice: String| Login::Ready {
        control: ["-o", "ControlMaster=no", "-o", &path]
            .map(str::to_owned)
            .into(),
        notice,
    };
    let alive = || async {
        let mut check = client(ssh, profile)?;
        check.args(["-O", "check", "-o", &path]).arg(&profile.host);
        anyhow::Ok(run(check, 5_000).await?["success"] == true)
    };
    let _starting = STARTING.lock().await;
    if socket.exists() && alive().await? {
        return Ok(ready(String::new()));
    }
    // Another dcl process may be logging in to the same host right now. Two
    // holders for one socket would leave one running for good.
    let lock = std::fs::File::create(socket.with_file_name("lock"))?;
    if lock.try_lock().is_err() {
        return Ok(direct());
    }
    let _lock = Unlock(lock);
    if socket.exists() {
        if alive().await? {
            return Ok(ready(String::new()));
        }
        let _ = std::fs::remove_file(socket);
    }
    let mut holder = client(ssh, profile)?;
    holder
        .args(["-f", "-N", "-o", "ControlMaster=yes", "-o", &path])
        .args(["-o", &format!("ControlPersist={IDLE_SECONDS}")])
        .arg(&profile.host);
    let login = run(holder, timeout_ms).await?;
    let notice = login["stderr"].as_str().unwrap_or_default().to_owned();
    if login["success"] == true {
        return Ok(ready(notice));
    }
    // Only sharing failed, for example on a file system without sockets.
    if ["unix_listener", "ControlPath", "ControlSocket"]
        .iter()
        .any(|word| notice.contains(word))
    {
        return Ok(direct());
    }
    Ok(Login::Failed(login))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Logs each start, and keeps a file where the client would keep its socket.
    const CLIENT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
for arg; do case "$arg" in ControlPath=*) path=${arg#ControlPath=};; esac; done
case " $* " in
  *" -O check "*) test -s "$path"; exit;;
  *" -f -N "*)
    echo login >>"$dir/log"
    test -f "$dir/refuse" && { echo "Permission denied" >&2; exit 255; }
    sleep 0.2; echo up >"$path"; echo "Added the host key" >&2; exit 0;;
esac
echo "command $path" >>"$dir/log"
echo done
"#;

    fn setup() -> (tempfile::TempDir, std::path::PathBuf, Profile) {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join("ssh");
        std::fs::write(&ssh, CLIENT).unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let profile = Profile {
            name: "test".into(),
            host: "h".into(),
            ..Default::default()
        };
        (dir, ssh, profile)
    }

    #[tokio::test]
    async fn parallel_and_later_calls_share_one_login() {
        let (dir, ssh, profile) = setup();
        let path = dir.path().join("socket");
        let call = || connect_at(&ssh, &profile, &path, 5_000);
        let (a, b) = tokio::join!(call(), call());
        let notices: Vec<_> = [a, b, call().await]
            .into_iter()
            .map(|login| match login.unwrap() {
                Login::Ready { control, notice } => {
                    assert!(control[3].ends_with("/socket"), "{control:?}");
                    notice
                }
                Login::Failed(result) => panic!("{result}"),
            })
            .collect();
        assert_eq!(notices, ["Added the host key", "", ""]);
        // The holder went away without removing its socket.
        std::fs::write(&path, "").unwrap();
        assert!(matches!(call().await.unwrap(), Login::Ready { .. }));
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert_eq!(log, "login\nlogin\n");
    }

    #[tokio::test]
    async fn a_refused_login_is_reported_and_not_tried_twice() {
        let (dir, ssh, profile) = setup();
        std::fs::write(dir.path().join("refuse"), "").unwrap();
        let path = dir.path().join("socket");
        let Login::Failed(result) = connect_at(&ssh, &profile, &path, 5_000).await.unwrap() else {
            panic!("the login was refused");
        };
        assert_eq!(result["exit_code"], 255);
        assert_eq!(result["stderr"], "Permission denied");
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert_eq!(log, "login\n");
    }

    #[test]
    fn sockets_are_private_and_differ_by_login() {
        let base = Path::new("/tmp");
        let (_dir, _, mut profile) = setup();
        let first = socket(base, &profile).unwrap();
        profile.password = Some("s3cret".into());
        assert_eq!(socket(base, &profile).unwrap(), first);
        profile.updated_at = "later".into();
        let second = socket(base, &profile).unwrap();
        profile.name = "other".into();
        let third = socket(base, &profile).unwrap();
        assert!(first != second && second != third);

        let open = tempfile::tempdir().unwrap();
        // SAFETY: geteuid takes no arguments and cannot fail.
        let shared = open
            .path()
            .join(format!("dcl-ssh-{}", unsafe { libc::geteuid() }));
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(socket(open.path(), &profile), None);
    }
}
