//! One Chrome on a persistent profile, used by several tasks at once.
//!
//! The task that launched Chrome (the host) writes its process ID next to the
//! profile. Another task joins with a window of its own and keeps a shared
//! lock while it works; the operating system drops that lock when the task
//! ends. Each guest lists the tabs it uses, so that no task sees, takes over
//! or closes a tab of another one.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Serialize, Deserialize)]
struct Host {
    pid: u32,
    display: Option<String>,
}

pub(crate) struct Share {
    dir: PathBuf,
    /// Shared by the guests; the host takes it alone before it ends Chrome.
    lock: File,
    /// A guest's list of the tabs it controlled, and the file it is kept in.
    guest: Option<(PathBuf, Mutex<Vec<String>>)>,
}

/// Next to the profile. The dot keeps it from being a profile name itself.
pub fn dir_of(profile: &Path) -> PathBuf {
    let mut name = profile.file_name().unwrap_or_default().to_owned();
    name.push(".tabs");
    profile.with_file_name(name)
}

/// A name no other guest uses, in this process or another.
fn guest_file() -> String {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{n}.guest", std::process::id())
}

fn open_lock(dir: &Path) -> Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .context("Cannot open the lock of a shared browser")
}

fn host_of(profile: &Path) -> Option<Host> {
    let host: Host = serde_json::from_slice(&std::fs::read(dir_of(profile).join("host")).ok()?).ok()?;
    (crate::chrome::profile_owner(profile) == Some(host.pid)).then_some(host)
}

/// The display of the Chrome that has `profile` open, when another task can
/// join it. `None` for any other Chrome.
pub fn joinable(profile: &Path) -> Option<Option<String>> {
    host_of(profile).map(|host| host.display)
}

impl Share {
    /// For the task that has just launched Chrome on `profile`.
    pub(crate) fn host(profile: &Path, pid: u32, display: Option<&str>) -> Result<Self> {
        let dir = dir_of(profile);
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        // Lists of guests of an earlier Chrome.
        for entry in std::fs::read_dir(&dir)?.flatten() {
            if entry.path().extension().is_some_and(|e| e == "guest") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        let lock = open_lock(&dir)?;
        let temp = dir.join("host.new");
        std::fs::write(
            &temp,
            serde_json::to_vec(&Host {
                pid,
                display: display.map(str::to_owned),
            })?,
        )?;
        std::fs::rename(temp, dir.join("host"))?;
        Ok(Self {
            dir,
            lock,
            guest: None,
        })
    }

    /// Joins the Chrome that has `profile` open. Returns its CDP address.
    pub(crate) fn join(profile: &Path) -> Result<(Self, String)> {
        let dir = dir_of(profile);
        let ended = || anyhow::anyhow!("The other task's browser on this profile is just closing; try again");
        host_of(profile).with_context(ended)?;
        let lock = open_lock(&dir)?;
        lock.try_lock_shared().map_err(|_| ended())?;
        // The host may have ended Chrome before the lock was taken.
        host_of(profile).with_context(ended)?;
        let port = std::fs::read_to_string(profile.join("DevToolsActivePort"))?;
        let ws = crate::chrome::parse_active_port(&port).with_context(ended)?;
        let file = dir.join(guest_file());
        Ok((
            Self {
                dir,
                lock,
                guest: Some((file, Mutex::default())),
            },
            ws,
        ))
    }

    pub(crate) fn is_guest(&self) -> bool {
        self.guest.is_some()
    }

    /// Notes a tab this task controls. The host needs no list.
    pub(crate) fn note(&self, id: &str) {
        let Some((file, ids)) = &self.guest else { return };
        let mut ids = ids.lock().unwrap();
        if ids.iter().any(|known| known == id) {
            return;
        }
        ids.push(id.to_owned());
        let temp = file.with_extension("new");
        if std::fs::write(&temp, ids.join("\n")).is_ok() {
            let _ = std::fs::rename(temp, file);
        }
    }

    /// Whether other tasks have tabs in this Chrome.
    pub(crate) fn has_guests(&self) -> bool {
        !self.guest_tabs().is_empty()
    }

    fn guest_tabs(&self) -> HashSet<String> {
        std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "guest"))
            .filter_map(|e| std::fs::read_to_string(e.path()).ok())
            .flat_map(|text| text.lines().map(str::to_owned).collect::<Vec<_>>())
            .collect()
    }

    /// The tabs among `infos` (CDP TargetInfo) this task may use: a guest's
    /// own ones, or for the host all but the guests'. A tab belongs to
    /// whoever has the tab that opened it.
    pub(crate) fn mine(&self, infos: &[Value]) -> HashSet<String> {
        let mut listed = match &self.guest {
            Some((_, ids)) => ids.lock().unwrap().iter().cloned().collect(),
            None => self.guest_tabs(),
        };
        loop {
            let before = listed.len();
            for info in infos {
                if info["openerId"].as_str().is_some_and(|id| listed.contains(id)) {
                    listed.extend(info["targetId"].as_str().map(str::to_owned));
                }
            }
            if listed.len() == before {
                break;
            }
        }
        infos
            .iter()
            .filter_map(|info| info["targetId"].as_str())
            .filter(|id| listed.contains(*id) == self.is_guest())
            .map(str::to_owned)
            .collect()
    }

    /// For the host: whether no guest is left. From then on none can join.
    pub(crate) fn end(&self) -> bool {
        self.lock.try_lock().is_ok()
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        if let Some((file, _)) = &self.guest {
            let _ = std::fs::remove_file(file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_tab_belongs_to_the_task_that_opened_it() {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("work");
        let host = Share::host(&profile, 1, None).unwrap();
        let guest = || Share {
            dir: dir_of(&profile),
            lock: open_lock(&dir_of(&profile)).unwrap(),
            guest: Some((dir_of(&profile).join(guest_file()), Mutex::default())),
        };
        let (b, c) = (guest(), guest());
        assert!(!host.has_guests());
        b.lock.try_lock_shared().unwrap();
        c.lock.try_lock_shared().unwrap();
        b.note("B1");
        c.note("C1");
        let infos = [
            json!({"targetId":"B3","openerId":"B2"}),
            json!({"targetId":"B2","openerId":"B1"}),
            json!({"targetId":"B1"}),
            json!({"targetId":"C1"}),
            json!({"targetId":"A1"}),
            json!({"targetId":"A2","openerId":"A1"}),
        ];
        let set = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
        assert_eq!(host.mine(&infos), set(&["A1", "A2"]));
        assert_eq!(b.mine(&infos), set(&["B1", "B2", "B3"]));
        assert_eq!(c.mine(&infos), set(&["C1"]));
        assert!(!host.end());
        drop(b);
        assert!(!host.end(), "one guest is left");
        drop(c);
        assert!(host.end() && !host.has_guests());
        // Nobody joins a Chrome that is ending, or one that no task hosts.
        assert!(open_lock(&dir_of(&profile)).unwrap().try_lock_shared().is_err());
        assert!(joinable(&profile).is_none() && Share::join(&profile).is_err());
    }
}
