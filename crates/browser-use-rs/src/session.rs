//! Ownership of a native page across tool calls, model turns and processes.
//!
//! A session (identified by the host's data directory and session ID) has at
//! most one native controller. Inside a process the controller lives in a
//! registry and outlives each tool call. Across processes an exclusive lock on
//! a per-session file decides who may control it; the operating system drops
//! that lock when its holder exits, so a crashed process never leaves a stale
//! owner. The native binding file is separate from dsb's `{base,id}` bindings
//! and is never migrated, overwritten or taken over by a task number.

use crate::script::PageSlot;
use crate::{ControlledPage, Endpoint, LaunchOptions, PageSource, TargetChoice};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Binding {
    backend: String,
    id: i64,
}

/// Files of one session under the host's native Browser state folder.
#[derive(Clone, Debug)]
pub struct Paths {
    pub binding: PathBuf,
    pub lock: PathBuf,
    pub profile: PathBuf,
    pub screenshots: PathBuf,
    /// Downloads of a Chrome this host launched.
    pub downloads: PathBuf,
    /// This session's Browser diagnostics (counts and durations only).
    pub stats: PathBuf,
    /// Never uploaded: this host's state (profiles included) and whatever
    /// the host adds, such as its data directory.
    pub protected: Vec<PathBuf>,
}

impl Paths {
    pub fn new(state: &Path, screenshots: &Path, session: &str) -> Self {
        let key = format!("{:x}", Sha256::digest(session.as_bytes()));
        Self {
            binding: state.join(format!("{key}.json")),
            lock: state.join(format!("{key}.lock")),
            profile: state.join(format!("{key}-profile")),
            screenshots: screenshots.join(&key[..16]),
            downloads: state.join(format!("{key}-downloads")),
            stats: state.join(format!("{key}-stats.json")),
            protected: vec![state.to_owned()],
        }
    }
}

/// A session's Browser diagnostics across its calls: how many there were,
/// where the time went and how much text went back to the model. Never page
/// content, input, addresses or credentials.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SessionStats {
    pub tool_calls: u64,
    pub failed_calls: u64,
    pub unknown_calls: u64,
    pub script_ms: u64,
    pub output_bytes: u64,
    pub page: crate::Stats,
    /// Unix seconds of the last call.
    pub updated: u64,
}

/// One finished Browser call, added to the session's totals.
#[derive(Clone, Debug, Default)]
pub struct CallStats {
    pub page: crate::Stats,
    pub script_ms: u64,
    pub output_bytes: u64,
    pub failed: bool,
    pub unknown: bool,
}

pub fn read_stats(paths: &Paths) -> Option<SessionStats> {
    serde_json::from_slice(&std::fs::read(&paths.stats).ok()?).ok()
}

/// Adds one call to the session's totals (best effort: diagnostics never
/// fail a call).
pub fn record_call(paths: &Paths, call: &CallStats) {
    let mut all = read_stats(paths).unwrap_or_default();
    all.tool_calls += 1;
    all.failed_calls += u64::from(call.failed);
    all.unknown_calls += u64::from(call.unknown);
    all.script_ms += call.script_ms;
    all.output_bytes += call.output_bytes;
    all.page.add(&call.page);
    all.updated = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let Some(dir) = paths.stats.parent() else {
        return;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec_pretty(&all) else {
        return;
    };
    let tmp = paths.stats.with_extension(format!("json.{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &paths.stats).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// The diagnostics as a short table for people.
pub fn stats_table(stats: &SessionStats) -> String {
    let secs = |ms: u64| format!("{:.2}s", ms as f64 / 1000.0);
    let size = |bytes: u64| {
        if bytes >= 1024 * 1024 {
            format!("{:.1} MB", bytes as f64 / 1048576.0)
        } else if bytes >= 1024 {
            format!("{:.1} KB", bytes as f64 / 1024.0)
        } else {
            format!("{bytes} B")
        }
    };
    let p = &stats.page;
    let rows = [
        ("Backend", "native".to_owned()),
        ("Tool calls", stats.tool_calls.to_string()),
        ("Browser steps", p.browser_steps.to_string()),
        ("Browser startup", secs(p.startup_ms)),
        ("CDP connect", secs(p.connect_ms)),
        ("Script time", secs(stats.script_ms)),
        ("Actions", secs(p.action_ms)),
        ("Element waiting", secs(p.locator_wait_ms)),
        ("Page waiting", secs(p.navigation_wait_ms)),
        ("Observation", secs(p.observation_ms)),
        ("Snapshot generation", secs(p.snapshot_ms)),
        ("Reads", secs(p.read_ms)),
        ("Output size", size(stats.output_bytes)),
        ("Failed calls", stats.failed_calls.to_string()),
        ("Failed steps", p.failures.to_string()),
        ("Unknown outcomes", (stats.unknown_calls.max(p.unknown_outcomes)).to_string()),
        ("Stale references", p.stale_refs.to_string()),
        ("Automatic retries", p.retries.to_string()),
    ];
    let mut out = String::from("Browser diagnostics\n\n");
    for (name, value) in rows {
        out.push_str(&format!("{name:<21}{value}\n"));
    }
    out
}

/// The logical task number of a session. Derived from the session, so a
/// resumed session keeps it, and kept inside JavaScript's exact integer range.
pub fn task_id(session: &str) -> i64 {
    let digest = Sha256::digest(format!("native:{session}").as_bytes());
    let head = u64::from_be_bytes(digest[..8].try_into().unwrap());
    ((head & ((1 << 52) - 1)) + 1) as i64
}

/// The native binding of a session, if one was ever made. Reading it never
/// starts anything and does not mean that a page is open.
pub fn saved_binding(paths: &Paths) -> Result<Option<i64>> {
    match std::fs::read(&paths.binding) {
        Ok(bytes) => {
            let bound: Binding =
                serde_json::from_slice(&bytes).context("Invalid native Browser binding")?;
            anyhow::ensure!(
                bound.backend == "native" && bound.id > 0,
                "Invalid native Browser binding"
            );
            Ok(Some(bound.id))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn bind(paths: &Paths, session: &str) -> Result<i64> {
    if let Some(id) = saved_binding(paths)? {
        return Ok(id);
    }
    let dir = paths.binding.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    let id = task_id(session);
    serde_json::to_writer(
        &mut file,
        &Binding {
            backend: "native".into(),
            id,
        },
    )?;
    match file.persist_noclobber(&paths.binding) {
        Ok(_) => Ok(id),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {
            saved_binding(paths)?.context("Native binding disappeared")
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("Another dcl process controls this session's native Browser; no script sent")]
    Busy,
    #[error("{0:#}")]
    Failed(anyhow::Error),
}

/// How a session gets a page when it has none.
#[derive(Clone, Debug)]
pub enum Opener {
    /// Launch a Chrome this host owns, with the session's private profile.
    Launch(LaunchOptions),
    /// Open a new tab in the browser at a configured CDP endpoint.
    Attach {
        endpoint: Endpoint,
        timeout: Duration,
    },
}

/// The controller of one session's native page in this process.
pub struct NativeSession {
    pub id: i64,
    pub paths: Paths,
    pub slot: PageSlot,
    run: tokio::sync::Mutex<()>,
    /// Held for the life of the controller; the OS releases it on exit.
    _lock: File,
    /// Set when a page of this controller ended without being closed.
    lost: Mutex<Option<String>>,
}

type Registry = Mutex<HashMap<PathBuf, Arc<NativeSession>>>;

fn registry() -> &'static Registry {
    static REGISTRY: std::sync::OnceLock<Registry> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

/// The controller for `session`, taking ownership if no other process has it.
pub fn open(paths: &Paths, session: &str) -> Result<Arc<NativeSession>, OpenError> {
    let mut sessions = registry().lock().unwrap();
    if let Some(found) = sessions.get(&paths.lock) {
        return Ok(found.clone());
    }
    let dir = paths.lock.parent().unwrap();
    std::fs::create_dir_all(dir).map_err(|e| OpenError::Failed(e.into()))?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&paths.lock)
        .map_err(|e| OpenError::Failed(e.into()))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(OpenError::Busy),
        Err(std::fs::TryLockError::Error(e)) => return Err(OpenError::Failed(e.into())),
    }
    let id = bind(paths, session).map_err(OpenError::Failed)?;
    let opened = Arc::new(NativeSession {
        id,
        paths: paths.clone(),
        slot: Arc::new(tokio::sync::Mutex::new(None)),
        run: tokio::sync::Mutex::new(()),
        _lock: lock,
        lost: Mutex::new(None),
    });
    sessions.insert(paths.lock.clone(), opened.clone());
    Ok(opened)
}

/// The controller in this process, without taking ownership.
pub fn current(paths: &Paths) -> Option<Arc<NativeSession>> {
    registry().lock().unwrap().get(&paths.lock).cloned()
}

impl NativeSession {
    /// One script at a time per session; a second caller gets `None` (Busy).
    pub fn begin(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.run.try_lock().ok()
    }

    /// Whether a live page exists now. A page whose Chrome ended is dropped
    /// and remembered, so the next result can say that it is gone.
    pub async fn has_live_page(&self) -> bool {
        let mut slot = self.slot.lock().await;
        if let Some(page) = slot.as_mut() {
            if page.alive() {
                return true;
            }
            let page = slot.take().unwrap();
            page.close().await;
            *self.lost.lock().unwrap() =
                Some("The previous native page ended (its browser exited, crashed or disconnected); what it showed is gone.".into());
        }
        false
    }

    /// Opens a page if none is live. Returns a note when a new page replaced
    /// one that had ended.
    pub async fn ensure_page(&self, opener: &Opener) -> Result<Option<String>> {
        if self.has_live_page().await {
            return Ok(None);
        }
        let source = match opener {
            Opener::Launch(options) => PageSource::Launch {
                options: options.clone(),
                profile: self.paths.profile.clone(),
            },
            Opener::Attach { endpoint, timeout } => PageSource::Attach {
                endpoint: endpoint.clone(),
                target: TargetChoice::NewTab,
                timeout: *timeout,
            },
        };
        let mut page = ControlledPage::open(&source, self.paths.screenshots.clone()).await?;
        let launched = matches!(opener, Opener::Launch(_));
        let on = |key: &str| std::env::var(key).is_ok_and(|v| v == "1");
        page.set_grants(crate::Grants {
            protected: self.paths.protected.clone(),
            files_local: launched,
            routes: on("DEEPSEEK_CODE_BROWSER_ALLOW_ROUTES"),
            cookies: on("DEEPSEEK_CODE_BROWSER_ALLOW_COOKIES"),
            download_dir: launched.then(|| self.paths.downloads.clone()),
            ..crate::Grants::default()
        });
        // Downloads land in this session's folder in a Chrome this host
        // owns; another browser's settings are left alone.
        if launched {
            if let Err(error) = page.enable_downloads(&self.paths.downloads).await {
                page.close().await;
                anyhow::bail!("{error}");
            }
        }
        *self.slot.lock().await = Some(page);
        Ok(self
            .lost
            .lock()
            .unwrap()
            .take()
            .map(|note| format!("{note} A new page was opened.")))
    }

    pub fn take_lost(&self) -> Option<String> {
        self.lost.lock().unwrap().take()
    }

    /// The live page's origin, without opening anything. `None` when there is
    /// no page; `Some(None)` when the page did not answer.
    pub async fn origin(&self) -> Option<Option<String>> {
        let slot = self.slot.lock().await;
        let page = slot.as_ref()?;
        Some(page.origin().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_ids_are_stable_positive_and_exact_in_javascript() {
        assert_eq!(task_id("s1"), task_id("s1"));
        assert_ne!(task_id("s1"), task_id("s2"));
        assert!((1..=(1i64 << 52)).contains(&task_id("s1")));
    }

    #[test]
    fn binding_is_created_once_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path(), dir.path(), "session-a");
        assert_eq!(saved_binding(&paths).unwrap(), None);
        let id = bind(&paths, "session-a").unwrap();
        assert_eq!(saved_binding(&paths).unwrap(), Some(id));
        // Even another session's derivation cannot replace an existing file.
        assert_eq!(bind(&paths, "other").unwrap(), id);
        std::fs::write(
            &paths.binding,
            br#"{"base":"http://127.0.0.1:10049","id":5}"#,
        )
        .unwrap();
        assert!(
            saved_binding(&paths).is_err(),
            "a dsb binding is not a native binding"
        );
    }

    #[test]
    fn a_session_has_one_owner_per_process_and_is_shared_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(dir.path(), dir.path(), "session-b");
        let first = open(&paths, "session-b").unwrap();
        let again = open(&paths, "session-b").unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        let held = first.begin().unwrap();
        assert!(
            again.begin().is_none(),
            "a second concurrent script is Busy"
        );
        drop(held);
        assert!(again.begin().is_some());
        // A lock held through another open file description, as another process would hold it, means Busy.
        let other = Paths::new(dir.path(), dir.path(), "session-c");
        std::fs::write(&other.lock, b"").unwrap();
        let foreign = File::options().write(true).open(&other.lock).unwrap();
        foreign.lock().unwrap();
        assert!(matches!(open(&other, "session-c"), Err(OpenError::Busy)));
        drop(foreign);
        assert!(open(&other, "session-c").is_ok());
    }
}
