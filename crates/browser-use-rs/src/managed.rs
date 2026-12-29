//! The CLI and native Browser must use the same state, PID checks and lock.
use crate::session;
use anyhow::{bail, ensure, Context, Result};
use std::path::PathBuf;
use std::time::Duration;

/// What `browser-use start` records for a session.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct ManagedState {
    pub pid: u32,
    pub endpoint: String,
    pub profile: PathBuf,
    pub headless: bool,
    #[serde(default, rename = "targetId")]
    pub target_id: Option<String>,
    #[serde(default)]
    pub uncertain: Option<[u8; 32]>,
    /// IDs of the extensions `start --extension` loaded.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Their folders: loaded again when the session's Chrome starts again,
    /// so the profile keeps its extensions and their settings.
    #[serde(default, rename = "extensionDirs")]
    pub extension_dirs: Vec<PathBuf>,
    #[serde(default, rename = "uploadDir")]
    pub upload_dir: Option<PathBuf>,
    #[serde(default, rename = "allowRoutes")]
    pub allow_routes: bool,
    #[serde(default, rename = "allowCookies")]
    pub allow_cookies: bool,
    #[serde(default, rename = "downloadDir")]
    pub download_dir: Option<PathBuf>,
}

/// A named managed session's files.
pub struct Managed {
    pub name: String,
    pub dir: PathBuf,
    pub profiles: PathBuf,
}

impl Managed {
    pub fn new(name: Option<&str>) -> Result<Self> {
        let name = name.unwrap_or("default");
        ensure!(
            session::valid_session_name(name),
            "--session must be 1-64 letters, digits, - or _"
        );
        let dir = match std::env::var_os("BROWSER_USE_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
                Some(dir) => PathBuf::from(dir).join("browser-use"),
                None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?)
                    .join(".local/state/browser-use"),
            },
        };
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            name: name.to_owned(),
            dir,
            profiles: session::shared_profiles_dir().context("No home for browser profiles")?,
        })
    }

    pub fn file(&self, suffix: &str) -> PathBuf {
        self.dir.join(format!("{}{suffix}", self.name))
    }

    pub fn screenshots(&self) -> PathBuf {
        self.file("-screenshots")
    }

    /// Files staged with `browser-use upload` for this session.
    pub fn staging(&self) -> crate::Staging {
        crate::Staging {
            dir: self.file("-uploads"),
        }
    }

    /// Protect both the shared root and any pre-migration CLI profiles.
    pub fn protected(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.to_string_lossy().ends_with("-profile"))
            .chain(std::iter::once(
                self.profiles
                    .canonicalize()
                    .unwrap_or_else(|_| self.profiles.clone()),
            ))
            .collect()
    }

    /// One command at a time per session; released by the OS on exit.
    pub fn try_lock(&self) -> Result<Option<std::fs::File>> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.file(".lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    pub fn wait_lock(&self) -> Result<std::fs::File> {
        for _ in 0..600 {
            if let Some(lock) = self.try_lock()? {
                return Ok(lock);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        bail!("session {:?} stayed busy for a minute", self.name)
    }

    pub fn load(&self) -> Result<Option<ManagedState>> {
        match std::fs::read(self.file(".json")) {
            Ok(bytes) => Ok(Some(
                serde_json::from_slice(&bytes).context("unreadable session state")?,
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, state: &ManagedState) -> Result<()> {
        let path = self.file(".json");
        let temp = self.file(".json.tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(state)?)?;
        std::fs::rename(&temp, &path)?;
        Ok(())
    }

    pub fn running(&self, state: &ManagedState) -> bool {
        state.pid > 1
            && state.pid <= i32::MAX as u32
            && state.profile == self.profiles.join(&self.name)
            && crate::chrome::is_detached_chrome(state.pid, &state.profile)
    }

    /// Attach only to the actual Chrome started for this name, never to an
    /// arbitrary endpoint supplied by a caller or left in a stale state file.
    pub async fn connect(&self, paths: &session::Paths) -> Result<crate::ControlledPage> {
        use crate::{chrome, ControlledPage, Endpoint, TargetChoice};
        let timeout = Duration::from_secs(10);
        ensure!(
            session::valid_session_name(&self.name) && self.profiles == paths.profiles,
            "Invalid session or profile root"
        );
        let profile = self.profiles.join(&self.name);
        ensure!(
            !profile.is_symlink()
                && !self.file(".json").is_symlink()
                && !self.file(".lock").is_symlink(),
            "Refusing a linked CLI session"
        );
        let lock = self.try_lock()?.context(
            "SESSION_BUSY: another task controls this CLI session; wait for it to detach",
        )?;
        let mut state = self
            .load()?
            .context("SESSION_NOT_RUNNING: check browser-use profiles before attaching")?;
        ensure!(
            self.running(&state) && chrome::profile_owner(&profile) == Some(state.pid),
            "SESSION_NOT_RUNNING: stale or mismatched Chrome owner; check browser-use doctor"
        );
        ensure!(
            state.uncertain.is_none(),
            "The CLI has an unknown outcome. Check it in the CLI before attaching; do not replay"
        );
        let port_file = profile.join("DevToolsActivePort");
        ensure!(
            !port_file.is_symlink(),
            "Refusing a linked DevTools port file"
        );
        let ws = chrome::parse_active_port(&std::fs::read_to_string(port_file)?)
            .context("Invalid DevTools port file")?;
        let origin = ws.split('/').nth(2).context("Missing local Chrome port")?;
        ensure!(
            state.endpoint == format!("http://{origin}"),
            "CLI session endpoint mismatch"
        );
        let endpoint = Endpoint::parse(&state.endpoint, false)?;
        ensure!(
            endpoint.websocket(timeout).await? == ws,
            "CLI session browser changed"
        );
        let pages = endpoint.pages(timeout).await?;
        let mut matches = pages.as_array().into_iter().flatten().filter(|p| {
            p["type"] == "page"
                && match &state.target_id {
                    Some(id) => p["targetId"] == id.as_str(),
                    None => matches!(p["url"].as_str(), Some("about:blank" | "about:")),
                }
        });
        let target = matches
            .next()
            .and_then(|p| p["targetId"].as_str())
            .context("SESSION_TAB_MISSING: select a tab with browser-use run --target ID first")?;
        ensure!(
            matches.next().is_none(),
            "Multiple blank tabs; select one with browser-use run --target ID first"
        );
        let mut page = ControlledPage::attach(
            &Endpoint::parse(&ws, false)?,
            &TargetChoice::Existing(target.into()),
            timeout,
            paths.screenshots.clone(),
        )
        .await?;
        ensure!(self.running(&state), "CLI browser ended during attachment");
        // Never inherit the CLI's wider upload, cookie or route permissions.
        page.set_grants(crate::Grants {
            protected: paths.protected.clone(),
            ..Default::default()
        });
        #[cfg(target_os = "linux")]
        let extensions_off = chrome::has_switch(state.pid, "--disable-extensions");
        #[cfg(not(target_os = "linux"))]
        let extensions_off = state.extensions.is_empty() && state.extension_dirs.is_empty();
        if !extensions_off || !state.extensions.is_empty() || !state.extension_dirs.is_empty() {
            let setup = session::profile_extensions(paths, &self.name)?.unwrap_or_default();
            page.check_attached_extensions(setup.vault_trusted);
        }
        if state.target_id.is_none() {
            state.target_id = Some(target.into());
            self.save(&state)?;
        }
        page.hold_cli_session(self.name.clone(), lock);
        Ok(page)
    }
}
