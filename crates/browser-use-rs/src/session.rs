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

/// The two hosts keep separate session state, but open the same named Chrome
/// profiles. BROWSER_USE_HOME also isolates profiles for tests and other users.
pub fn shared_profiles_dir() -> Option<PathBuf> {
    let dir = |key| {
        std::env::var_os(key)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    if let Some(home) = dir("BROWSER_USE_HOME") {
        return Some(home.join("profiles"));
    }
    let state = dir("XDG_STATE_HOME")
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|h| h.join(".local/state")))?;
    Some(state.join("browsers/profiles"))
}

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
    /// The persistent profile this session last chose, if any.
    pub choice: PathBuf,
    /// Persistent named profiles, shared by the host's sessions (each used
    /// by one session at a time).
    pub profiles: PathBuf,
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
            choice: state.join(format!("{key}.profile-choice")),
            profiles: state.join("profiles"),
            protected: vec![state.to_owned()],
        }
    }

    pub fn with_profiles(mut self, profiles: PathBuf) -> Self {
        self.protected.push(profiles.clone());
        self.profiles = profiles;
        self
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

/// Which Chrome profile a launched page uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileChoice {
    /// A fresh private profile, removed when the page closes (the default).
    Temporary,
    /// A persistent named profile: sign-ins, cookies and site storage stay.
    Named(String),
}

/// A managed CLI session name is also a single profile directory component.
pub fn valid_session_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl ProfileChoice {
    /// `temporary`, or a name of 1..64 letters, digits, `-` and `_`.
    pub fn parse(name: &str) -> Result<Self> {
        if name == "temporary" {
            return Ok(Self::Temporary);
        }
        anyhow::ensure!(
            valid_session_name(name),
            "A profile name has 1 to 64 letters, digits, - or _ (or is \"temporary\")"
        );
        Ok(Self::Named(name.to_owned()))
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Temporary => "temporary",
            Self::Named(name) => name,
        }
    }
}

/// The session's saved profile choice (`Temporary` when it never chose).
pub fn saved_choice(paths: &Paths) -> ProfileChoice {
    std::fs::read_to_string(&paths.choice)
        .ok()
        .and_then(|text| ProfileChoice::parse(text.trim()).ok())
        .unwrap_or(ProfileChoice::Temporary)
}

/// One persistent profile as `dcl browser profiles` lists it.
#[derive(Clone, Debug, Serialize)]
pub struct ProfileInfo {
    pub name: String,
    pub in_use: bool,
    /// Unix seconds when Chrome last wrote to it.
    pub modified: u64,
}

/// The host's persistent profiles; never reads their contents.
pub fn list_profiles(paths: &Paths) -> Vec<ProfileInfo> {
    // `temporary` names a disposable page here, not a CLI session.
    let mut profiles = list_profiles_in(&paths.profiles);
    profiles.retain(|p| p.name != "temporary");
    profiles
}

pub fn list_profiles_in(root: &Path) -> Vec<ProfileInfo> {
    let mut out: Vec<ProfileInfo> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            valid_session_name(&name).then_some(())?;
            let modified = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            Some(ProfileInfo {
                in_use: in_use(root, &name),
                name,
                modified,
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Whether a session or another Chrome has the profile `name` open now.
pub fn profile_in_use(paths: &Paths, name: &str) -> bool {
    in_use(&paths.profiles, name)
}

/// Whether `name` is open in another task's Chrome that this one can join
/// with a window of its own.
pub fn profile_joinable(paths: &Paths, name: &str) -> bool {
    crate::share::joinable(&paths.profiles.join(name)).is_some()
}

/// Report the Chrome owner when available. During startup only the
/// launcher's advisory lock may exist; never infer a PID from a stale file.
pub fn profile_busy_message(root: &Path, name: &str) -> String {
    let owner = crate::chrome::profile_owner(&root.join(name))
        .map(|pid| format!("Chrome (process {pid})"))
        .or_else(|| launcher_owner(&root.join(format!("{name}.lock"))))
        .unwrap_or_else(|| "another browser session (owner PID unavailable)".into());
    format!("PROFILE_BUSY: the profile {name} is in use by {owner}. Ask the user to close that browser window; do not close it yourself or remove locks.")
}

#[cfg(target_os = "linux")]
fn launcher_owner(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::symlink_metadata(path).ok()?;
    let key = format!(
        "{:02x}:{:02x}:{}",
        libc::major(file.dev()),
        libc::minor(file.dev()),
        file.ino()
    );
    std::fs::read_to_string("/proc/locks")
        .ok()?
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.nth(4)?.parse::<u32>().ok()?;
            (fields.next()? == key && pid > 0)
                .then(|| format!("the profile launcher (process {pid})"))
        })
}

#[cfg(not(target_os = "linux"))]
fn launcher_owner(_: &Path) -> Option<String> {
    None
}

fn in_use(root: &Path, name: &str) -> bool {
    if crate::chrome::profile_owner(&root.join(name)).is_some() {
        return true;
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .open(root.join(format!("{name}.lock")))
    {
        Ok(file) => matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)),
        Err(_) => false,
    }
}

fn ensure_profiles_dir(root: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(root)?;
    Ok(())
}

/// Serialize both launchers and deletion. After the CLI exits, a detached
/// Chrome holds its own SingletonLock until it has finished writing data.
pub fn lock_profile(root: &Path, name: &str) -> Result<File> {
    anyhow::ensure!(valid_session_name(name), "Invalid profile name");
    ensure_profiles_dir(root)?;
    let dir = root.join(name);
    anyhow::ensure!(!dir.is_symlink(), "A profile cannot be a symbolic link");
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(format!("{name}.lock")))?;
    match lock.try_lock() {
        Ok(()) if crate::chrome::profile_owner(&dir).is_none() => Ok(lock),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        _ => anyhow::bail!("{} (no script sent)", profile_busy_message(root, name)),
    }
}

/// Deletes the persistent profile `name` (its sign-ins and site data). Only
/// for an explicit request of the person; refused while it is in use.
pub fn delete_profile(paths: &Paths, name: &str) -> Result<()> {
    let ProfileChoice::Named(name) = ProfileChoice::parse(name)? else {
        anyhow::bail!("\"temporary\" is not a stored profile");
    };
    delete_profile_in(&paths.profiles, &name)
}

pub fn delete_profile_in(root: &Path, name: &str) -> Result<()> {
    let _lock = lock_profile(root, name)?;
    let dir = root.join(name);
    anyhow::ensure!(dir.is_dir(), "No profile named {name}");
    std::fs::remove_dir_all(&dir).with_context(|| format!("Cannot delete the profile {name}"))?;
    let _ = std::fs::remove_file(root.join(format!("{name}.extensions.json")));
    let _ = std::fs::remove_dir_all(crate::share::dir_of(&dir));
    // Keep the lock inode: another launcher may already have opened it.
    Ok(())
}

fn extensions_file(paths: &Paths, name: &str) -> PathBuf {
    paths.profiles.join(format!("{name}.extensions.json"))
}

/// The extensions the host set up for a persistent profile; `None` when the
/// profile runs without extensions (the default).
pub fn profile_extensions(paths: &Paths, name: &str) -> Result<Option<crate::ExtensionSetup>> {
    match std::fs::read(extensions_file(paths, name)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).with_context(|| {
            format!("The extension settings of the profile {name} are not valid JSON")
        })?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Changes a profile's extension settings. With `create`, a profile without
/// them gets extensions turned on; otherwise nothing changes for it. Takes
/// effect the next time the profile's Chrome starts.
pub fn change_profile_extensions(
    paths: &Paths,
    name: &str,
    create: bool,
    change: impl FnOnce(&mut crate::ExtensionSetup) -> Result<()>,
) -> Result<Option<crate::ExtensionSetup>> {
    let ProfileChoice::Named(name) = ProfileChoice::parse(name)? else {
        anyhow::bail!("a temporary profile has no extensions; name a persistent profile");
    };
    let mut setup = match profile_extensions(paths, &name)? {
        Some(setup) => setup,
        None if create => crate::ExtensionSetup::default(),
        None => return Ok(None),
    };
    change(&mut setup)?;
    ensure_profiles_dir(&paths.profiles)?;
    let file = extensions_file(paths, &name);
    let temp = file.with_extension(format!("json.{}", std::process::id()));
    std::fs::write(&temp, serde_json::to_vec_pretty(&setup)?)?;
    std::fs::rename(&temp, &file)?;
    Ok(Some(setup))
}

/// Turns extensions off for a profile: its Chrome then starts without them.
/// Their files and settings stay in the profile.
pub fn turn_off_extensions(paths: &Paths, name: &str) -> Result<bool> {
    match std::fs::remove_file(extensions_file(paths, name)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// The ID Chrome gives an unpacked extension in `dir`: from the manifest's
/// key when it has one, otherwise from the folder's path.
pub fn unpacked_extension_id(dir: &Path) -> Result<String> {
    use base64::Engine;
    let dir = dir
        .canonicalize()
        .with_context(|| format!("the extension folder {} does not exist", dir.display()))?;
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dir.join("manifest.json"))
            .with_context(|| format!("{} has no manifest.json", dir.display()))?,
    )
    .context("manifest.json is not valid JSON")?;
    let digest = match manifest["key"].as_str() {
        Some(key) => Sha256::digest(
            base64::engine::general_purpose::STANDARD
                .decode(key.trim())
                .context("the manifest's key is not Base64")?,
        ),
        None => Sha256::digest(dir.as_os_str().as_encoded_bytes()),
    };
    Ok(digest[..16]
        .iter()
        .flat_map(|b| [b >> 4, b & 15])
        .map(|n| (b'a' + n) as char)
        .collect())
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
    /// The profile of the live page, and its lock while it is open.
    profile: Mutex<Option<(ProfileChoice, Option<File>)>>,
    display: Mutex<Option<String>>,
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
        profile: Mutex::new(None),
        display: Mutex::new(None),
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
        // No page: no hold on a persistent profile either (the choice itself
        // is kept for the next page).
        if let Some((_, hold)) = self.profile.lock().unwrap().as_mut() {
            hold.take();
        }
        false
    }

    /// Opens a page if none is live. Returns a note when a new page replaced
    /// one that had ended.
    pub async fn ensure_page(&self, opener: &Opener) -> Result<Option<String>> {
        self.ensure_page_with(opener, None).await
    }

    /// The profile of the live page, if one is open.
    pub fn page_profile(&self) -> Option<ProfileChoice> {
        self.profile.lock().unwrap().as_ref().map(|(choice, _)| choice.clone())
    }

    /// The display this host started the live page's Chrome on.
    pub fn page_display(&self) -> Option<String> {
        self.display.lock().unwrap().clone()
    }

    /// Like [`Self::ensure_page`], with the profile to use: `None` keeps the
    /// session's saved choice. A live page with another profile is kept and
    /// the call is refused (the page must be closed first).
    pub async fn ensure_page_with(
        &self,
        opener: &Opener,
        wanted: Option<ProfileChoice>,
    ) -> Result<Option<String>> {
        let live = self.has_live_page().await;
        let wanted = wanted.unwrap_or_else(|| {
            self.page_profile().unwrap_or_else(|| saved_choice(&self.paths))
        });
        if live {
            let current = self.page_profile().unwrap_or(ProfileChoice::Temporary);
            anyhow::ensure!(
                current == wanted || matches!(opener, Opener::Attach { .. }),
                "PROFILE_MISMATCH: this task's page uses the profile {}; close it first with browserUse.close({{}}) to use {} (no script sent)",
                current.label(),
                wanted.label()
            );
            return Ok(None);
        }
        // The page is gone: so is its hold on a profile.
        *self.profile.lock().unwrap() = None;
        let mut joined_display = None;
        let (source, hold) = match (opener, &wanted) {
            (Opener::Attach { .. }, ProfileChoice::Named(name)) => anyhow::bail!(
                "The profile {name} applies to a browser this host starts; with a configured CDP endpoint the browser's own profile is used (no script sent)"
            ),
            (Opener::Launch(options), ProfileChoice::Named(name)) => {
                let profile = self.paths.profiles.join(name);
                let mut options = options.clone();
                options.extensions = profile_extensions(&self.paths, name)?;
                match lock_profile(&self.paths.profiles, name) {
                    Ok(lock) => (PageSource::LaunchPersistent { options, profile }, Some(lock)),
                    Err(busy) => {
                        let Some(display) = crate::share::joinable(&profile) else {
                            return Err(busy);
                        };
                        joined_display = Some(display);
                        (PageSource::Join { options, profile }, None)
                    }
                }
            }
            (Opener::Launch(options), ProfileChoice::Temporary) => (
                PageSource::Launch {
                    options: options.clone(),
                    profile: self.paths.profile.clone(),
                },
                None,
            ),
            (Opener::Attach { endpoint, timeout }, ProfileChoice::Temporary) => (
                PageSource::Attach {
                    endpoint: endpoint.clone(),
                    target: TargetChoice::NewTab,
                    timeout: *timeout,
                },
                None,
            ),
        };
        let mut note = self.open_page(opener, source).await?;
        if joined_display.is_some() {
            let joined = format!(
                "The profile {} is already open in another task's browser, so this task got its own window there with the same sign-ins. Signing out affects both tasks. Downloads are not available in this window.",
                wanted.label()
            );
            note = Some(note.map_or(joined.clone(), |lost| format!("{lost} {joined}")));
        }
        if let ProfileChoice::Named(name) = &wanted {
            // Removals are done once the profile's Chrome applied them.
            let _ = change_profile_extensions(&self.paths, name, false, |setup| {
                setup.uninstall.clear();
                Ok(())
            });
            if let Some(page) = self.slot.lock().await.as_mut() {
                page.set_profile_name(Some(name.clone()));
            }
        }
        let _ = std::fs::write(&self.paths.choice, wanted.label());
        *self.profile.lock().unwrap() = Some((wanted, hold));
        *self.display.lock().unwrap() = match opener {
            _ if joined_display.is_some() => joined_display.flatten(),
            Opener::Launch(options) => options.display.clone().or_else(|| std::env::var("DISPLAY").ok()),
            Opener::Attach { .. } => None,
        };
        Ok(note)
    }

    async fn open_page(&self, opener: &Opener, source: PageSource) -> Result<Option<String>> {
        let mut page = ControlledPage::open(&source, self.paths.screenshots.clone()).await?;
        let launched = matches!(opener, Opener::Launch(_));
        // The download folder is a setting of the whole browser.
        let downloads = launched && !page.joined();
        let on = |key: &str| std::env::var(key).is_ok_and(|v| v == "1");
        page.set_grants(crate::Grants {
            protected: self.paths.protected.clone(),
            files_local: launched,
            routes: on("DEEPSEEK_CODE_BROWSER_ALLOW_ROUTES"),
            cookies: on("DEEPSEEK_CODE_BROWSER_ALLOW_COOKIES"),
            download_dir: downloads.then(|| self.paths.downloads.clone()),
            extensions: page.granted_extensions(),
            ..crate::Grants::default()
        });
        // Downloads land in this session's folder in a Chrome this host
        // owns; another browser's settings are left alone.
        if downloads {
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
