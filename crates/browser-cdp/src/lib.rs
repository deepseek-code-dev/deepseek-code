//! The native CDP driver of DeepSeek Code's Browser.
//!
//! It either launches a Chrome that this host owns (sandboxed, private
//! profile, loopback debugging port) or attaches to a browser that someone
//! else runs, locally or on a remote Windows or Linux host, through an
//! endpoint from the host's configuration. Only the operations in
//! [`OPERATIONS`] reach the page; nothing accepts a CDP method or an address
//! from a script.

mod cdp;
mod flat;
pub mod chrome;
pub mod connect;
mod grants;
pub mod privacy;
pub use privacy::mask_text;
mod page;
pub mod share;

pub use cdp::Notice;
pub use connect::{Endpoint, TargetChoice};
pub use grants::{
    clean_name, is_extension_id, sensitive, Grants, Staging, UploadFile, MAX_UPLOAD_BYTES,
    MAX_UPLOAD_FILES,
};
pub use page::{redact_url, OpError, Spec, ACTION_TIMEOUT, NAVIGATION_TIMEOUT, PAGE_CALL_LIMIT};

use anyhow::Result;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Operations a script may request. Anything else is rejected before it
/// reaches Chrome. `true` marks operations that may change the page.
pub const OPERATIONS: &[(&str, bool)] = &[
    ("goto", true),
    ("title", false),
    ("url", false),
    ("evaluate", true),
    ("click", true),
    ("fill", true),
    ("press", true),
    ("selectOption", true),
    ("check", true),
    ("hover", true),
    ("dblclick", true),
    ("type", true),
    ("keyboard", true),
    ("history", true),
    ("elementEvaluate", true),
    ("setInputFiles", true),
    ("dragTo", true),
    ("route", true),
    ("unroute", true),
    ("setCookies", true),
    ("clearCookies", true),
    ("cookies", false),
    ("networkMark", false),
    ("waitForResponse", false),
    ("waitForRequest", false),
    ("responseBody", false),
    ("dialogPolicy", false),
    ("dialogs", false),
    ("waitForPopup", false),
    ("downloadMark", false),
    ("waitForDownload", false),
    ("pdf", false),
    ("read", false),
    ("expect", false),
    ("waitForURL", false),
    ("waitForLoadState", false),
    ("waitForTimeout", false),
    ("content", false),
    ("textContent", false),
    ("count", false),
    ("waitFor", false),
    ("screenshot", false),
    ("getBrowserState", false),
    ("signInState", false),
    ("targets", false),
    ("frames", false),
    ("frameInfo", false),
    ("snapshot", false),
    ("observe", false),
    ("waitForAny", false),
    ("clickAndObserve", true),
    ("resumeAfterVerification", false),
    ("attach", false),
    ("detach", false),
    ("closeTab", true),
    ("status", false),
    ("waitForFunction", false),
    ("events", false),
    ("newTab", true),
    ("extensions", false),
    ("extensionPage", false),
];

pub fn may_change_page(op: &str) -> bool {
    OPERATIONS
        .iter()
        .any(|(name, changes)| *name == op && *changes)
}

/// How a page is started.
#[derive(Clone, Debug)]
pub struct LaunchOptions {
    pub executable: PathBuf,
    /// Optional local X11 display, applied only to the Chrome child.
    pub display: Option<String>,
    /// Only for explicit test configurations; acceptance runs are visible.
    pub headless: bool,
    pub startup_timeout: Duration,
    /// Extensions for a persistent profile, from the host's own settings
    /// (never from a script). `None`: Chrome runs with extensions off.
    pub extensions: Option<ExtensionSetup>,
}

/// What the host set up for a profile's extensions. Applied each time its
/// Chrome starts; the profile keeps their settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExtensionSetup {
    /// Unpacked extension folders to load.
    #[serde(default)]
    pub load: Vec<PathBuf>,
    /// IDs to keep turned off.
    #[serde(default)]
    pub disabled: Vec<String>,
    /// IDs of unpacked extensions to remove from the profile.
    #[serde(default)]
    pub uninstall: Vec<String>,
    /// IDs the person allows in a browser that types Vault values.
    #[serde(default, rename = "vaultTrusted")]
    pub vault_trusted: Vec<String>,
}

impl LaunchOptions {
    pub fn discover() -> Result<Self> {
        Ok(Self {
            executable: chrome::availability()?,
            display: None,
            headless: false,
            startup_timeout: Duration::from_secs(30),
            extensions: None,
        })
    }
}

/// Where the controlled page comes from.
#[derive(Clone, Debug)]
pub enum PageSource {
    /// Launch Chrome with its profile at `profile` (removed first if it
    /// exists, and again on close).
    Launch {
        options: LaunchOptions,
        profile: PathBuf,
    },
    /// Launch Chrome with the persistent profile at `profile`, which stays
    /// (sign-ins, cookies, site storage) when the page closes.
    LaunchPersistent {
        options: LaunchOptions,
        profile: PathBuf,
    },
    /// Open a window in the Chrome that another task launched on the
    /// persistent profile at `profile`.
    Join {
        options: LaunchOptions,
        profile: PathBuf,
    },
    /// Attach to a configured CDP endpoint, local or remote.
    Attach {
        endpoint: Endpoint,
        target: TargetChoice,
        timeout: Duration,
    },
}

/// The one page this host controls: in a Chrome it launched, or in a browser
/// it attached to.
pub struct ControlledPage {
    chrome: Option<chrome::ChromeProcess>,
    driver: Option<cdp::Driver>,
    screenshots: PathBuf,
    shots: u32,
    grants: Grants,
    stats: Stats,
    /// The persistent profile this page's browser uses, for status.
    profile_name: Option<String>,
    /// Kept with the connection, so even a script that fails after detach releases it.
    cli_lock: Option<std::fs::File>,
    /// Screenshots this host saved since the last `take_captures`.
    captures: Vec<PathBuf>,
    /// This Chrome runs extensions (a profile the host set up for them).
    extensions_on: bool,
    /// Extensions the person allows near Vault values.
    vault_trusted: Vec<String>,
}

/// Where this page's time went, for diagnostics only: counts and
/// durations, never page content, input or addresses.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct Stats {
    pub browser_steps: u64,
    pub startup_ms: u64,
    pub connect_ms: u64,
    pub action_ms: u64,
    pub locator_wait_ms: u64,
    pub navigation_wait_ms: u64,
    pub observation_ms: u64,
    pub snapshot_ms: u64,
    pub read_ms: u64,
    pub failures: u64,
    pub unknown_outcomes: u64,
    pub stale_refs: u64,
    pub retries: u64,
}

impl Stats {
    /// Adds `other` to these totals.
    pub fn add(&mut self, other: &Stats) {
        self.browser_steps += other.browser_steps;
        self.startup_ms += other.startup_ms;
        self.connect_ms += other.connect_ms;
        self.action_ms += other.action_ms;
        self.locator_wait_ms += other.locator_wait_ms;
        self.navigation_wait_ms += other.navigation_wait_ms;
        self.observation_ms += other.observation_ms;
        self.snapshot_ms += other.snapshot_ms;
        self.read_ms += other.read_ms;
        self.failures += other.failures;
        self.unknown_outcomes += other.unknown_outcomes;
        self.stale_refs += other.stale_refs;
        self.retries += other.retries;
    }

    fn record(&mut self, op: &str, took: Duration, result: &Result<Value, OpError>) {
        let ms = took.as_millis() as u64;
        self.browser_steps += 1;
        match op {
            "goto" | "history" | "waitForURL" | "waitForLoadState" | "waitForPopup" | "resumeAfterVerification" => {
                self.navigation_wait_ms += ms
            }
            "observe" | "waitForAny" | "waitFor" | "waitForResponse" | "waitForRequest" | "waitForDownload" | "expect" | "signInState" => {
                self.observation_ms += ms
            }
            "snapshot" | "frames" | "getBrowserState" => self.snapshot_ms += ms,
            _ if may_change_page(op) => self.action_ms += ms,
            _ => self.read_ms += ms,
        }
        match result {
            Ok(_) => {}
            Err(OpError::OutcomeUnknown(_)) => self.unknown_outcomes += 1,
            Err(error) => {
                self.failures += 1;
                if error.reason() == "stale_ref" {
                    self.stale_refs += 1;
                }
            }
        }
    }
}

impl ControlledPage {
    /// The screenshots this host itself wrote since the last call, oldest
    /// first. Never a path a script or page named.
    pub fn take_captures(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.captures)
    }

    /// Names the persistent profile of this page's browser (status only).
    pub fn set_profile_name(&mut self, name: Option<String>) {
        self.profile_name = name;
    }

    /// The persistent profile this page's browser uses, if any.
    pub fn profile_name(&self) -> Option<&str> {
        self.profile_name.as_deref()
    }

    pub fn hold_cli_session(&mut self, name: String, lock: std::fs::File) {
        self.profile_name = Some(name);
        self.cli_lock = Some(lock);
    }

    pub fn cli_session(&self) -> Option<&str> {
        self.cli_lock.as_ref().and(self.profile_name())
    }

    /// What the host allows this page beyond the defaults.
    pub fn set_grants(&mut self, grants: Grants) {
        self.grants = grants;
        // A Chrome this host started reads this machine's disk.
        if self.chrome.is_some() {
            self.grants.files_local = true;
        }
    }

    pub async fn open(source: &PageSource, screenshots: PathBuf) -> Result<Self> {
        match source {
            PageSource::Launch { options, profile } => {
                Self::launch(options, profile.clone(), screenshots).await
            }
            PageSource::LaunchPersistent { options, profile } => {
                Self::launch_with(options, profile.clone(), screenshots, true).await
            }
            PageSource::Join { options, profile } => Self::join(options, profile, screenshots).await,
            PageSource::Attach {
                endpoint,
                target,
                timeout,
            } => Self::attach(endpoint, target, *timeout, screenshots).await,
        }
    }

    /// Attaches to a browser this host does not own. Closing later closes
    /// only a tab this host opened, and never the browser.
    pub async fn attach(
        endpoint: &Endpoint,
        target: &TargetChoice,
        timeout: Duration,
        screenshots: PathBuf,
    ) -> Result<Self> {
        let started = Instant::now();
        let deadline = Instant::now() + timeout;
        let ws = endpoint.websocket(timeout).await?;
        let target = match target {
            TargetChoice::NewTab => cdp::Target::NewTab,
            TargetChoice::Existing(id) => cdp::Target::Existing(id.clone()),
        };
        let driver = tokio::time::timeout_at(deadline.into(), cdp::Driver::connect(&ws, target, None))
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "The CDP endpoint {} did not accept the connection in time",
                    endpoint.display()
                )
            })??;
        Ok(Self {
            chrome: None,
            driver: Some(driver),
            screenshots,
            shots: 0,
            grants: Grants::default(),
            stats: Stats {
                connect_ms: started.elapsed().as_millis() as u64,
                ..Stats::default()
            },
            profile_name: None,
            cli_lock: None,
            captures: Vec::new(),
            extensions_on: false,
            vault_trusted: Vec::new(),
        })
    }

    /// Opens a window of this task's own in another task's Chrome.
    async fn join(options: &LaunchOptions, profile: &Path, screenshots: PathBuf) -> Result<Self> {
        let started = Instant::now();
        let (share, ws) = share::Share::join(profile)?;
        let driver = tokio::time::timeout(
            options.startup_timeout,
            cdp::Driver::connect(&ws, cdp::Target::NewWindow, Some(std::sync::Arc::new(share))),
        )
        .await
        .map_err(|_| anyhow::anyhow!("The other task's browser did not accept the connection in time"))??;
        let setup = options.extensions.as_ref();
        Ok(Self {
            chrome: None,
            driver: Some(driver),
            screenshots,
            shots: 0,
            grants: Grants::default(),
            stats: Stats {
                connect_ms: started.elapsed().as_millis() as u64,
                ..Stats::default()
            },
            profile_name: None,
            cli_lock: None,
            captures: Vec::new(),
            extensions_on: setup.is_some(),
            vault_trusted: setup.map(|s| s.vault_trusted.clone()).unwrap_or_default(),
        })
    }

    /// Whether this task is a guest in another task's browser.
    pub fn joined(&self) -> bool {
        self.driver.as_ref().is_some_and(cdp::Driver::is_guest)
    }

    /// Saves downloads into `dir` (browser-wide, for as long as this
    /// connection lasts); `page.waitForDownload()` then reports them.
    pub async fn enable_downloads(&self, dir: &Path) -> Result<(), OpError> {
        std::fs::create_dir_all(dir).map_err(|e| OpError::NotSent {
            reason: "io_error",
            message: format!("cannot create the download folder: {e}"),
        })?;
        let dir = dir.canonicalize().map_err(|e| OpError::NotSent {
            reason: "io_error",
            message: e.to_string(),
        })?;
        let driver = self.driver()?;
        driver
            .browser_call(
                "Browser.setDownloadBehavior",
                json!({"behavior": "allowAndName", "downloadPath": dir, "eventsEnabled": true}),
            )
            .await
            .map_err(|e| OpError::NotSent {
                reason: "cdp_error",
                message: format!("cannot allow downloads: {e:#}"),
            })?;
        *driver.extras.download_dir.lock().unwrap() = Some(dir);
        Ok(())
    }

    /// Refuses downloads browser-wide for as long as this connection lasts.
    /// For a browser this host started and keeps running across connections.
    pub async fn deny_downloads(&self) -> Result<(), OpError> {
        self.driver()?
            .browser_call("Browser.setDownloadBehavior", json!({"behavior": "deny"}))
            .await
            .map(|_| ())
            .map_err(|e| OpError::NotSent {
                reason: "cdp_error",
                message: format!("cannot refuse downloads: {e:#}"),
            })
    }

    /// Whether this host launched the browser (and close ends it).
    pub fn owns_browser(&self) -> bool {
        self.chrome.is_some()
    }

    /// Launches Chrome with its profile at `profile` (removed first if it
    /// exists, and again on close) and saves screenshots under `screenshots`.
    pub async fn launch(
        options: &LaunchOptions,
        profile: PathBuf,
        screenshots: PathBuf,
    ) -> Result<Self> {
        Self::launch_with(options, profile, screenshots, false).await
    }

    async fn launch_with(
        options: &LaunchOptions,
        profile: PathBuf,
        screenshots: PathBuf,
        persistent: bool,
    ) -> Result<Self> {
        let started = Instant::now();
        let deadline = Instant::now() + options.startup_timeout;
        let setup = options.extensions.as_ref().filter(|_| persistent);
        let kept = persistent.then(|| profile.clone());
        let chrome = chrome::ChromeProcess::start(
            &options.executable,
            options.headless,
            profile,
            deadline,
            persistent,
            setup.is_some(),
            options.display.as_deref(),
        )
        .await?;
        let launched = Instant::now();
        // Without it other tasks find the profile busy, as before.
        let share = match (&kept, persistent) {
            (Some(profile), true) => share::Share::host(profile, chrome.pid, options.display.as_deref())
                .ok()
                .map(std::sync::Arc::new),
            _ => None,
        };
        let driver = match tokio::time::timeout_at(
            deadline.into(),
            cdp::Driver::connect(&chrome.ws_url, cdp::Target::Launched, share),
        )
        .await
        {
            Ok(Ok(driver)) => driver,
            Ok(Err(error)) => {
                chrome.shutdown().await;
                return Err(error);
            }
            Err(_) => {
                chrome.shutdown().await;
                anyhow::bail!("Chrome did not accept the CDP connection in time");
            }
        };
        let mut granted = Vec::new();
        if let Some(setup) = setup {
            match apply_extensions(&chrome.ws_url, setup).await {
                Ok(ids) => granted = ids,
                Err(error) => {
                    driver.close().await;
                    chrome.shutdown().await;
                    return Err(error);
                }
            }
        }
        Ok(Self {
            chrome: Some(chrome),
            driver: Some(driver),
            screenshots,
            shots: 0,
            extensions_on: setup.is_some(),
            vault_trusted: setup.map(|s| s.vault_trusted.clone()).unwrap_or_default(),
            grants: Grants {
                files_local: true,
                extensions: granted,
                ..Grants::default()
            },
            stats: Stats {
                startup_ms: launched.duration_since(started).as_millis() as u64,
                connect_ms: launched.elapsed().as_millis() as u64,
                ..Stats::default()
            },
            profile_name: None,
            cli_lock: None,
            captures: Vec::new(),
        })
    }

    pub fn pid(&self) -> Option<u32> {
        self.chrome.as_ref().map(|c| c.pid)
    }

    /// Whether the process and its connection are still there.
    pub fn alive(&mut self) -> bool {
        self.driver.as_ref().is_some_and(cdp::Driver::connected)
            && self.chrome.as_mut().is_none_or(|c| c.is_running())
    }

    fn driver(&self) -> Result<&cdp::Driver, OpError> {
        self.driver.as_ref().ok_or(OpError::NotSent {
            reason: "no_page",
            message: "the page is closed".into(),
        })
    }

    /// Every address in `text` as the model may see it. Values that the same
    /// page may need again become `{browser.env.NAME}` variables of this
    /// session; nothing else in the text changes.
    pub fn mask_text(&self, text: &str) -> String {
        match &self.driver {
            Some(driver) => driver.mask.lock().unwrap().mask_text(text),
            None => mask_text(text),
        }
    }

    /// [`Self::mask_text`] for every string in a JSON value.
    pub fn mask_value(&self, value: &mut Value) {
        match value {
            Value::String(text) => {
                if text.contains("://") {
                    *text = self.mask_text(text);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|v| self.mask_value(v)),
            Value::Object(map) => map.values_mut().for_each(|v| self.mask_value(v)),
            _ => {}
        }
    }

    pub fn take_notices(&self) -> Vec<Notice> {
        self.driver
            .as_ref()
            .map(cdp::Driver::take_notices)
            .unwrap_or_default()
    }

    pub async fn origin(&self) -> Option<String> {
        self.driver.as_ref()?.origin().await
    }

    pub fn login_mark(&self) -> Option<(String, u64)> {
        Some((
            self.target_id()?,
            self.driver.as_ref()?.network_mark().as_u64()?,
        ))
    }

    /// Never expose network data to a protected script's caller.
    pub async fn login_rejected_since(&self, mark: &(String, u64)) -> bool {
        let Some(driver) = self.driver.as_ref() else {
            return false;
        };
        driver.target_id() == mark.0
            && self
                .origin()
                .await
                .is_some_and(|origin| driver.login_rejected_since(mark.1, &origin))
    }

    /// Runs one operation. `budget` is what is left of the script's time.
    /// With `frames`, the operation acts inside that chain of iframes.
    pub async fn run(
        &mut self,
        op: &str,
        args: &Value,
        budget: Duration,
    ) -> Result<Value, OpError> {
        let started = Instant::now();
        let waited = self.driver.as_ref().map(cdp::Driver::locator_wait_ms).unwrap_or(0);
        let result = self.run_inner(op, args, budget).await;
        self.stats.record(op, started.elapsed(), &result);
        if let Some(driver) = &self.driver {
            self.stats.locator_wait_ms += driver.locator_wait_ms().saturating_sub(waited);
        }
        result
    }

    /// This page's diagnostics so far; `take` also starts them again.
    pub fn stats(&mut self, take: bool) -> Stats {
        if take {
            std::mem::take(&mut self.stats)
        } else {
            self.stats.clone()
        }
    }

    async fn run_inner(
        &mut self,
        op: &str,
        args: &Value,
        budget: Duration,
    ) -> Result<Value, OpError> {
        if op == "newTab" {
            return self.new_tab().await;
        }
        if op == "extensions" || op == "extensionPage" {
            return self.extension_op(op, args).await;
        }
        if !matches!(op, "targets" | "status" | "attach" | "detach") {
            self.recover_closed_tab(op).await?;
        }
        // An @N reference carries the frames of its element.
        let reference = if args["selector"].is_string() || !args["by"].is_null() {
            Spec::parse(args).ok().and_then(|spec| spec.reference())
        } else {
            None
        };
        let chain = match &args["frames"] {
            Value::Null if reference.is_some() => {
                self.driver()?.ref_path(reference.unwrap_or_default())?
            }
            _ if reference.is_some() => {
                return Err(OpError::NotSent {
                    reason: "invalid_argument",
                    message: "an @ref already names its frame; use it on the page, not inside a frameLocator".into(),
                })
            }
            Value::Null => Vec::new(),
            Value::Array(list) if !list.is_empty() && list.len() <= 8 => list
                .iter()
                .map(|f| {
                    let nth = f["nth"].as_i64();
                    Spec::parse(f).map(|s| (s, nth))
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => {
                return Err(OpError::NotSent {
                    reason: "invalid_argument",
                    message: "frames must be a list of up to 8 iframe locators".into(),
                })
            }
        };
        if chain.is_empty() {
            return self.run_read(op, args, budget).await;
        }
        if let Err(error) = self
            .driver()?
            .enter_frames(&chain, ACTION_TIMEOUT.min(budget))
            .await
        {
            self.driver()?.leave_frames();
            return Err(error);
        }
        let result = self.run_op(op, args, budget).await;
        if let Ok(driver) = self.driver() {
            driver.leave_frames();
        }
        result
    }

    /// A fixed read that met a document being replaced (navigation, SPA
    /// re-render, frame swap) looks again, a few times, within the budget.
    /// Nothing that can change the page is ever repeated here.
    async fn run_read(&mut self, op: &str, args: &Value, budget: Duration) -> Result<Value, OpError> {
        const READS: &[&str] = &["title", "url", "content", "textContent", "read", "count", "getBrowserState", "isVisible"];
        let deadline = std::time::Instant::now() + budget;
        let mut tries = 0;
        loop {
            let result = self.run_op(op, args, deadline.saturating_duration_since(std::time::Instant::now())).await;
            let retry = matches!(&result, Err(OpError::Failed { reason: "page_changed", .. }))
                && READS.contains(&op)
                && !may_change_page(op)
                && tries < 3
                && deadline.saturating_duration_since(std::time::Instant::now()) > Duration::from_millis(400);
            if !retry {
                return result;
            }
            tries += 1;
            self.stats.retries += 1;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn run_op(&mut self, op: &str, args: &Value, budget: Duration) -> Result<Value, OpError> {
        let invalid = |message: &str| OpError::NotSent {
            reason: "invalid_argument",
            message: message.to_owned(),
        };
        let text = |key: &str| {
            args[key]
                .as_str()
                .ok_or_else(|| invalid(&format!("{op} needs a string {key}")))
        };
        let nth = match &args["nth"] {
            Value::Null => None,
            Value::Number(n) => Some(
                n.as_i64()
                    .filter(|n| n.unsigned_abs() <= 100_000)
                    .ok_or_else(|| invalid("nth must be an integer"))?,
            ),
            _ => return Err(invalid("nth must be an integer")),
        };
        let timeout = |default: Duration| -> Result<Duration, OpError> {
            let wanted = match &args["timeout"] {
                Value::Null => default,
                Value::Number(ms) => Duration::from_millis(
                    ms.as_u64()
                        .filter(|ms| *ms <= 900_000)
                        .ok_or_else(|| invalid("timeout must be 0..900000 ms"))?,
                ),
                _ => return Err(invalid("timeout must be a number of milliseconds")),
            };
            Ok(wanted.min(budget))
        };
        let spec = || Spec::parse(args);
        if op == "screenshot" {
            self.shots += 1;
            let name = format!("shot-{}-{}.png", std::process::id(), self.shots);
            let dir = self.screenshots.clone();
            let element = if args["selector"].is_null() && args["by"].is_null() {
                None
            } else {
                Some(spec()?)
            };
            let full = args["fullPage"] == true;
            let shot = if element.is_none() && !full {
                self.driver()?.screenshot(&dir, &name).await
            } else {
                self.driver()?
                    .screenshot_area(
                        &dir,
                        &name,
                        element.as_ref().map(|s| (s, nth)),
                        full,
                        timeout(ACTION_TIMEOUT)?,
                    )
                    .await
            };
            if shot.is_ok() {
                self.captures.push(dir.join(&name));
            }
            return shot;
        }
        if op == "status" {
            let driver = self.driver()?;
            let (browser, tab) = match driver.ownership {
                _ if driver.is_guest() => ("started by another task on the same profile", "this task's"),
                cdp::Ownership::Browser => ("started by this task", "this task's"),
                cdp::Ownership::Tab => ("configured by the host", "opened by this task"),
                cdp::Ownership::Attached => ("configured by the host", "attached (not opened by this task)"),
            };
            let profile = match (&self.profile_name, self.chrome.is_some()) {
                (Some(name), _) => name.clone(),
                (None, true) => "temporary (removed when the page closes)".into(),
                (None, false) => "the configured browser's own".into(),
            };
            return Ok(json!({
                "profile": profile,
                "browser": if self.cli_lock.is_some() { "browser-use session" } else { browser },
                "tab": tab,
                "targetId": driver.target_id(),
                "url": driver.show_url(driver.read("location.href").await.ok().as_ref().and_then(Value::as_str).unwrap_or_default()),
            }));
        }
        if op == "attach" {
            let id = text("targetId")?.to_owned();
            let driver = self.driver.as_mut().ok_or(OpError::NotSent {
                reason: "no_page",
                message: "the page is closed".into(),
            })?;
            driver.use_target(&id).await.map_err(|e| OpError::NotSent {
                reason: "invalid_target",
                message: format!("{e:#}"),
            })?;
            // A tab behind another one answers clicks seconds late and slows
            // its timers. In someone else's browser, leave their tab in front.
            if driver.has_own_tabs() {
                let _ = driver.call("Page.bringToFront", json!({})).await;
            }
            return Ok(json!({"attached": id}));
        }
        if op == "waitForPopup" {
            let id = self
                .driver()?
                .next_popup(timeout(NAVIGATION_TIMEOUT)?)
                .await?;
            if args["attach"] != false {
                let driver = self.driver.as_mut().ok_or(OpError::NotSent {
                    reason: "no_page",
                    message: "the page is closed".into(),
                })?;
                driver
                    .use_target_keeping(&id, true)
                    .await
                    .map_err(|e| OpError::Failed {
                        reason: "popup_closed",
                        message: format!("the new tab could not be taken over: {e:#}"),
                    })?;
            }
            return Ok(json!({"targetId": id, "attached": args["attach"] != false}));
        }
        if op == "pdf" {
            self.shots += 1;
            let name = format!("page-{}-{}.pdf", std::process::id(), self.shots);
            let dir = self.screenshots.clone();
            return self
                .driver()?
                .pdf(&dir, &name, timeout(NAVIGATION_TIMEOUT)?)
                .await;
        }
        let gate = |on: bool, what: &str| {
            if on {
                Ok(())
            } else {
                Err(OpError::NotSent {
                    reason: "not_allowed",
                    message: format!(
                        "{what} is off; the host turns it on (browser-use: --allow-{})",
                        if what == "request interception" {
                            "routes"
                        } else {
                            "cookies"
                        }
                    ),
                })
            }
        };
        let since = args["since"].as_u64().unwrap_or(0);
        let driver = self.driver()?;
        match op {
            "networkMark" | "downloadMark" => Ok(driver.network_mark()),
            "waitForResponse" | "waitForRequest" => {
                let pattern = page::extras::UrlPattern::parse(&args["pattern"])?;
                let kind = if op == "waitForResponse" {
                    "response"
                } else {
                    "request"
                };
                driver
                    .wait_network(kind, &pattern, since, timeout(Duration::from_secs(30))?)
                    .await
            }
            "responseBody" => {
                driver
                    .response_body(&args["requestId"], timeout(Duration::from_secs(30))?)
                    .await
            }
            "route" => {
                gate(self.grants.routes, "request interception")?;
                driver.route(&args["pattern"], &args["handler"]).await
            }
            "unroute" => {
                gate(self.grants.routes, "request interception")?;
                driver
                    .unroute(args.get("pattern").filter(|p| !p.is_null()))
                    .await
            }
            "cookies" => {
                gate(self.grants.cookies, "cookie access")?;
                driver.cookies(&args["urls"]).await
            }
            "setCookies" => {
                gate(self.grants.cookies, "cookie access")?;
                driver.set_cookies(&args["cookies"]).await
            }
            "clearCookies" => {
                gate(self.grants.cookies, "cookie access")?;
                driver.clear_cookies(&args["filter"]).await
            }
            "dialogPolicy" => driver.set_dialog_policy(args),
            "dialogs" => Ok(driver.dialog_log()),
            "events" => {
                let types: Vec<String> = match &args["types"] {
                    Value::Null => Vec::new(),
                    Value::Array(list) => list
                        .iter()
                        .map(|t| {
                            t.as_str()
                                .filter(|t| matches!(*t, "console" | "pageerror" | "request" | "response" | "requestfailed" | "dialog" | "download"))
                                .map(str::to_owned)
                                .ok_or_else(|| invalid("events types: console, pageerror, request, response, requestfailed, dialog, download"))
                        })
                        .collect::<Result<_, _>>()?,
                    _ => return Err(invalid("types must be a list")),
                };
                let since = args["since"].as_u64().unwrap_or(0);
                let limit = args["limit"].as_u64().unwrap_or(50).clamp(1, 200) as usize;
                Ok(driver.events(&types, since, limit))
            }
            "waitForDownload" => {
                driver
                    .wait_download(since, timeout(Duration::from_secs(120))?)
                    .await
            }
            "dragTo" => {
                let to = &args["to"];
                let target = Spec::parse(to)?;
                let target_nth = to["nth"].as_i64();
                driver
                    .drag_to(&spec()?, nth, &target, target_nth, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "targets" => driver.targets().await.map_err(|e| OpError::Failed {
                reason: "cdp_error",
                message: format!("{e:#}"),
            }),
            "goto" => {
                // `{browser.env.NAME}` stands for a value the model never saw.
                let url = driver.mask.lock().unwrap().resolve(text("url")?).map_err(|message| OpError::NotSent {
                    reason: "variable",
                    message,
                })?;
                driver
                    .goto(
                        &url,
                        &self.grants.extensions,
                        timeout(NAVIGATION_TIMEOUT)?,
                    )
                    .await
            }
            "title" => driver.read("document.title").await,
            "url" => driver.read("location.href").await,
            "evaluate" => {
                let source = text("source")?;
                let arg = args.get("arg").filter(|_| args["hasArg"] == true);
                driver
                    .evaluate(source, arg, PAGE_CALL_LIMIT.min(budget))
                    .await
            }
            "click" => driver.click(&spec()?, nth, timeout(ACTION_TIMEOUT)?).await,
            "fill" => {
                driver
                    .fill(&spec()?, nth, text("value")?, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "press" => {
                driver
                    .press(&spec()?, nth, text("key")?, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "selectOption" => {
                driver
                    .select_option(
                        &spec()?,
                        nth,
                        text("value")?,
                        &args["match"],
                        timeout(ACTION_TIMEOUT)?,
                    )
                    .await
            }
            "textContent" => {
                driver
                    .text_content(&spec()?, nth, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "count" => driver.count(&spec()?).await,
            "waitFor" => {
                let state = args["state"].as_str().unwrap_or("visible");
                driver
                    .wait_for(&spec()?, nth, state, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "check" => {
                let checked = args["checked"]
                    .as_bool()
                    .ok_or_else(|| invalid("check needs checked: true or false"))?;
                driver
                    .set_checked(&spec()?, nth, checked, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "hover" => driver.hover(&spec()?, nth, timeout(ACTION_TIMEOUT)?).await,
            "setInputFiles" => {
                let files = self.grants.upload_files(&args["files"])?;
                driver
                    .set_input_files(
                        &spec()?,
                        nth,
                        &files,
                        self.grants.files_local,
                        timeout(ACTION_TIMEOUT)?,
                    )
                    .await
            }
            "dblclick" => {
                driver
                    .click_count(&spec()?, nth, timeout(ACTION_TIMEOUT)?, 2)
                    .await
            }
            "type" => {
                driver
                    .type_text(&spec()?, nth, text("text")?, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "keyboard" => {
                let action = text("action")?;
                if !matches!(action, "press" | "type") {
                    return Err(invalid("keyboard action must be press or type"));
                }
                driver.keyboard(action, text("text")?).await
            }
            "history" => {
                let which = text("which")?;
                if !matches!(which, "goBack" | "goForward" | "reload") {
                    return Err(invalid("history needs goBack, goForward or reload"));
                }
                driver.history(which, timeout(NAVIGATION_TIMEOUT)?).await
            }
            "elementEvaluate" => {
                let source = text("source")?;
                let arg = args.get("arg").filter(|_| args["hasArg"] == true);
                driver
                    .element_evaluate(&spec()?, nth, source, arg, timeout(PAGE_CALL_LIMIT)?)
                    .await
            }
            "read" => {
                let arg = args["arg"].as_str();
                driver
                    .read_element(&spec()?, nth, text("what")?, arg, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "expect" => {
                let matcher = text("matcher")?;
                let target = if args["page"] == true {
                    None
                } else {
                    Some(spec()?)
                };
                driver
                    .expect(
                        target.as_ref().map(|s| (s, nth)),
                        matcher,
                        &args["expected"],
                        args["not"] == true,
                        timeout(Duration::from_secs(5))?,
                    )
                    .await
            }
            "waitForURL" => {
                driver
                    .wait_for_url(&args["pattern"], timeout(NAVIGATION_TIMEOUT)?)
                    .await
            }
            "waitForLoadState" => {
                driver
                    .wait_for_load_state(
                        args["state"].as_str().unwrap_or("load"),
                        timeout(NAVIGATION_TIMEOUT)?,
                    )
                    .await
            }
            "waitForTimeout" => {
                let ms = args["ms"]
                    .as_u64()
                    .ok_or_else(|| invalid("waitForTimeout needs milliseconds"))?;
                tokio::time::sleep(Duration::from_millis(ms).min(budget)).await;
                Ok(Value::Null)
            }
            "content" => driver.content().await,
            "getBrowserState" => driver.browser_state(args["includeElements"] == true).await,
            "snapshot" => driver.snapshot(args, timeout(Duration::from_secs(15))?).await,
            "observe" => driver.observe(args, timeout(Duration::from_secs(5))?).await,
            "waitForAny" => {
                let conds = page::observe::conditions(&args["conditions"])?;
                driver
                    .wait_for_any(
                        &conds,
                        args["allFrames"] == true,
                        timeout(Duration::from_secs(10))?,
                    )
                    .await
            }
            "waitForFunction" => {
                driver
                    .wait_for_function(
                        text("source")?,
                        &args["arg"],
                        timeout(Duration::from_secs(10))?,
                    )
                    .await
            }
            "clickAndObserve" => {
                driver
                    .click_and_observe(&spec()?, nth, args, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "frames" => driver.frames(timeout(Duration::from_secs(10))?).await,
            "frameInfo" => driver.frame_info().await,
            "signInState" => driver.sign_in_state(timeout(Duration::from_secs(3))?).await,
            "resumeAfterVerification" => {
                driver
                    .resume_after_verification(timeout(Duration::from_secs(120))?)
                    .await
            }
            _ => Err(OpError::NotSent {
                reason: "unsupported",
                message: format!("{op} is not supported by the native Browser"),
            }),
        }
    }

    /// The CDP target id of the controlled page, while connected.
    pub fn target_id(&self) -> Option<String> {
        self.driver.as_ref().map(cdp::Driver::target_id)
    }

    /// Closing the controller for a borrowed tab only disconnects from it.
    pub fn borrowed_target(&self) -> Option<String> {
        self.driver
            .as_ref()
            .filter(|driver| matches!(driver.ownership, cdp::Ownership::Attached))
            .map(cdp::Driver::target_id)
    }

    /// Disconnects and leaves a tab this host opened in an attached browser
    /// open, so a later process can attach to it by its target id. A Chrome
    /// this host launched still ends here.
    pub async fn detach(mut self) {
        if let Some(driver) = self.driver.as_mut() {
            driver.keep_tab();
        }
        self.close().await;
    }

    /// browserUse.detach(): stops controlling a page of a browser this host
    /// did not start; the tab and the browser stay as they are. A browser
    /// this host started has nothing to detach from (close ends it).
    pub async fn detach_page(mut self) -> Result<(), (Self, OpError)> {
        if self.chrome.is_some() {
            return Err((self, OpError::NotSent {
                reason: "not_allowed",
                message: "this task started its own browser; browserUse.close({}) ends it (nothing was detached)".into(),
            }));
        }
        if let Some(mut driver) = self.driver.take() {
            driver.keep_tab();
            driver.close().await;
        }
        Ok(())
    }

    /// Closes the current tab where this task may: a tab it opened, or one
    /// of several tabs of a browser it started (control moves to another of
    /// them). Returns whether this task still has a page.
    pub async fn close_tab(&mut self) -> Result<bool, OpError> {
        let driver = self.driver.as_mut().ok_or(OpError::NotSent {
            reason: "no_page",
            message: "the page is closed".into(),
        })?;
        match driver.ownership {
            cdp::Ownership::Tab if !driver.is_guest() => Ok(false),
            cdp::Ownership::Attached => Err(OpError::NotSent {
                reason: "not_allowed",
                message: "this tab was not opened by this task; browserUse.detach() stops controlling it and leaves it open (nothing was closed)".into(),
            }),
            cdp::Ownership::Tab | cdp::Ownership::Browser => {
                let own = driver.target_id();
                let others: Vec<String> = driver
                    .targets()
                    .await
                    .map_err(|e| OpError::Failed { reason: "cdp_error", message: format!("{e:#}") })?
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|t| t["type"] == "page" && t["targetId"].as_str() != Some(own.as_str()))
                    .filter_map(|t| t["targetId"].as_str().map(str::to_owned))
                    .collect();
                let Some(next) = others.first() else {
                    return Ok(false);
                };
                driver
                    .browser_call("Target.closeTarget", json!({"targetId": own}))
                    .await
                    .map_err(|e| OpError::OutcomeUnknown(format!("closing the tab was sent but not confirmed: {e:#}")))?;
                driver
                    .use_target_keeping(next, true)
                    .await
                    .map_err(|e| OpError::Failed { reason: "cdp_error", message: format!("the tab closed; switching to another tab failed: {e:#}") })?;
                Ok(true)
            }
        }
    }

    /// When the controlled tab was closed (by the page or the user), takes
    /// over another tab of a browser this host launched. An action is not
    /// sent then, since it was meant for the closed page.
    async fn recover_closed_tab(&mut self, op: &str) -> Result<(), OpError> {
        let Some(driver) = self.driver.as_mut() else { return Ok(()) };
        if !driver.tab_gone() {
            return Ok(());
        }
        let closed = |extra: &str| OpError::NotSent {
            reason: "tab_closed",
            message: format!("the tab this task used was closed; {extra}"),
        };
        if !driver.has_own_tabs() {
            return Err(closed("browserUse.newTab() opens a new one, or browserUse.targets() and browserUse.attach() take an open one (nothing was done)"));
        }
        let next = driver
            .targets()
            .await
            .ok()
            .and_then(|list| {
                list.as_array()?
                    .iter()
                    .filter(|t| t["type"] == "page")
                    .filter_map(|t| t["targetId"].as_str().map(str::to_owned))
                    .last()
            });
        let Some(next) = next else {
            return Err(closed("no other tab is open; browserUse.newTab() opens one (nothing was done)"));
        };
        driver
            .use_target_keeping(&next, true)
            .await
            .map_err(|e| closed(&format!("switching to another tab failed: {e:#}")))?;
        let url = driver.read("location.href").await.ok();
        let url = driver.show_url(url.as_ref().and_then(Value::as_str).unwrap_or_default());
        if OPERATIONS.iter().any(|(name, action)| *name == op && *action) {
            return Err(closed(&format!("now controlling the other open tab ({url}). Nothing was done; check this page, then try again")));
        }
        driver.notices.lock().unwrap().push(cdp::Notice {
            kind: "tab",
            detail: format!("the tab this task used was closed; now controlling the other open tab ({url})"),
            action: None,
        });
        Ok(())
    }

    /// The extensions of this browser, and the address of one of their
    /// pages (options, popup or another page of the extension) for goto.
    async fn extension_op(&mut self, op: &str, args: &Value) -> Result<Value, OpError> {
        let Some(ws) = self.driver.as_ref().filter(|_| self.extensions_on).map(|d| d.ws_url().to_owned()) else {
            if op == "extensions" {
                return Ok(json!({"available": false, "extensions": [], "note": "extensions are off in this browser; the host turns them on for a persistent profile"}));
            }
            return Err(OpError::NotSent { reason: "not_allowed", message: "extensions are off in this browser; the host turns them on for a persistent profile".into() });
        };
        let list = list_extensions(&ws)
            .await
            .map_err(|e| OpError::Failed { reason: "cdp_error", message: format!("{e:#}") })?;
        // In a profile the person set up for extensions, pages of extensions
        // they added since launch (from the Web Store) may be opened too.
        // Another browser's extensions stay as the host granted them.
        for e in list.iter().filter(|_| self.chrome.is_some()) {
            if let Some(id) = e["id"].as_str() {
                if !self.grants.extensions.iter().any(|g| g == id) {
                    self.grants.extensions.push(id.to_owned());
                }
            }
        }
        if op == "extensions" {
            return Ok(json!({"available": true, "extensions": list}));
        }
        let id = args["id"].as_str().unwrap_or_default();
        let found = list.iter().find(|e| e["id"] == id || e["name"] == id).ok_or_else(|| OpError::NotSent {
            reason: "not_found",
            message: format!("no extension {id:?} in this browser; browserUse.extensions() lists them"),
        })?;
        let granted = found["id"].as_str().is_some_and(|id| self.grants.extensions.iter().any(|g| g == id));
        if !granted {
            return Err(OpError::NotSent {
                reason: "not_allowed",
                message: "the host has not allowed this extension's pages (browser-use: --allow-extension ID)".into(),
            });
        }
        let page = args["page"].as_str().unwrap_or("options");
        let path = match found["pages"][page].as_str() {
            Some(path) => path.to_owned(),
            None if page != "options" && page != "popup" && extension_path_ok(page) => page.trim_start_matches('/').to_owned(),
            None => {
                return Err(OpError::NotSent {
                    reason: "not_found",
                    message: format!("the extension has no {page} page"),
                })
            }
        };
        Ok(json!(format!("chrome-extension://{}/{}", found["id"].as_str().unwrap_or_default(), path)))
    }

    /// Names of enabled extensions that the person has not trusted with Vault
    /// values (empty when extensions are off).
    pub async fn untrusted_extensions(&self) -> Result<Vec<String>> {
        Ok(self
            .enabled_extensions()
            .await?
            .into_iter()
            .filter(|(id, _)| !self.vault_trusted.iter().any(|t| t == id))
            .map(|(id, name)| if name.is_empty() { id } else { name })
            .collect())
    }

    /// The host started this browser with extensions (for example
    /// `browser-use start --extension`): scripts may list them and open
    /// their pages.
    pub fn set_extensions_on(&mut self) {
        self.extensions_on = true;
    }

    /// The CLI may have loaded extensions, but it cannot confer Vault trust.
    pub fn check_attached_extensions(&mut self, trusted: Vec<String>) {
        self.extensions_on = true;
        self.vault_trusted = trusted;
    }

    /// IDs of the extensions whose pages scripts may open now.
    pub fn granted_extensions(&self) -> Vec<String> {
        self.grants.extensions.clone()
    }

    /// The IDs and names of this browser's enabled extensions (empty when
    /// extensions are off), for the host's own checks such as the Vault's.
    pub async fn enabled_extensions(&self) -> Result<Vec<(String, String)>> {
        let Some(driver) = self.driver.as_ref().filter(|_| self.extensions_on) else {
            return Ok(Vec::new());
        };
        Ok(list_extensions(driver.ws_url())
            .await?
            .into_iter()
            .filter(|e| e["enabled"] == true)
            .map(|e| (e["id"].as_str().unwrap_or_default().to_owned(), e["name"].as_str().unwrap_or_default().to_owned()))
            .collect())
    }

    /// Opens a new blank tab in this task's browser and controls it. The
    /// previous tab stays open.
    async fn new_tab(&mut self) -> Result<Value, OpError> {
        let driver = self.driver.as_mut().ok_or(OpError::NotSent {
            reason: "no_page",
            message: "the page is closed".into(),
        })?;
        if !driver.has_own_tabs() {
            return Err(OpError::NotSent {
                reason: "not_allowed",
                message: "this browser is not this task's own; browserUse.targets() and browserUse.attach() take one of its open tabs (nothing was opened)".into(),
            });
        }
        let id = driver
            .create_tab()
            .await
            .map_err(|e| OpError::Failed { reason: "cdp_error", message: format!("{e:#}") })?;
        driver
            .use_target_keeping(&id, true)
            .await
            .map_err(|e| OpError::Failed { reason: "cdp_error", message: format!("the new tab opened but could not be taken over: {e:#}") })?;
        Ok(json!({"targetId": id}))
    }

    /// Closes what this host owns: its Chrome (and a temporary profile), or
    /// the tab it opened. An attached page is only detached. A Chrome that
    /// other tasks still use stays until the last of them is done.
    pub async fn close(mut self) {
        let share = self.driver.as_ref().and_then(|driver| driver.share.clone());
        if let Some(share) = share.filter(|share| !share.is_guest() && !share.end()) {
            if let Some(mut chrome) = self.chrome.take() {
                if let Some(driver) = self.driver.take() {
                    driver.leave().await;
                }
                tokio::spawn(async move {
                    while chrome.is_running() && !share.end() {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    let _ = tokio::time::timeout(Duration::from_secs(3), close_browser(&chrome.ws_url)).await;
                    chrome.shutdown().await;
                });
                return;
            }
        }
        if let Some(driver) = self.driver.take() {
            driver.close().await;
        }
        if let Some(chrome) = self.chrome.take() {
            chrome.shutdown().await;
        }
    }
}

/// Asks a Chrome to quit cleanly (it writes cookies and storage to its
/// profile first). The caller still ends the process if it does not exit.
pub async fn close_browser(ws_url: &str) -> Result<()> {
    cdp::browser_command(ws_url, "Browser.close", json!({}))
        .await
        .map(|_| ())
}

/// Loads the unpacked extension in `dir` into a browser this host started
/// with extensions allowed, and returns its ID. Host configuration only.
pub async fn load_extension(ws_url: &str, dir: &Path) -> Result<String> {
    let dir = dir
        .canonicalize()
        .map_err(|_| anyhow::anyhow!("the extension folder {} does not exist", dir.display()))?;
    anyhow::ensure!(
        dir.join("manifest.json").is_file(),
        "{} has no manifest.json; pass the unpacked extension's folder",
        dir.display()
    );
    let path = dir
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("the extension folder's path is not UTF-8"))?;
    let reply = cdp::browser_command(ws_url, "Extensions.loadUnpacked", json!({"path": path}))
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "Chrome did not load the extension in {}: {e:#}",
                dir.display()
            )
        })?;
    let id = reply["id"].as_str().unwrap_or_default();
    anyhow::ensure!(is_extension_id(id), "Chrome returned no extension ID");
    Ok(id.to_owned())
}

/// Loads, turns off and removes extensions as the host set them up, and
/// returns the IDs of every extension the profile then has (their pages may
/// be opened). Host configuration only.
async fn apply_extensions(ws_url: &str, setup: &ExtensionSetup) -> Result<Vec<String>> {
    for id in &setup.uninstall {
        anyhow::ensure!(is_extension_id(id), "{id} is not an extension ID");
        // Gone already is fine.
        let _ = cdp::browser_command(ws_url, "Extensions.uninstall", json!({"id": id})).await;
    }
    for dir in &setup.load {
        load_extension(ws_url, dir).await?;
    }
    let list = list_extensions(ws_url).await?;
    for e in &list {
        let id = e["id"].as_str().unwrap_or_default();
        let off = setup.disabled.iter().any(|d| d == id);
        if e["enabled"].as_bool() == Some(off) {
            set_extension_enabled(ws_url, id, !off).await?;
        }
    }
    Ok(list
        .iter()
        .filter_map(|e| e["id"].as_str().map(str::to_owned))
        .collect())
}

/// The profile's extensions: id, name, version, enabled and the pages a
/// script may open. Never their files or settings.
pub async fn list_extensions(ws_url: &str) -> Result<Vec<Value>> {
    let reply = cdp::browser_command(ws_url, "Extensions.getExtensions", json!({}))
        .await
        .map_err(|e| anyhow::anyhow!("Chrome did not list its extensions: {e:#}"))?;
    Ok(reply["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            let pages = e["path"].as_str().map(|p| extension_pages(Path::new(p))).unwrap_or_default();
            json!({
                "id": e["id"],
                "name": e["name"],
                "version": e["version"],
                "enabled": e["enabled"],
                "pages": pages,
            })
        })
        .collect())
}

/// The options and popup pages that an extension's manifest names.
fn extension_pages(dir: &Path) -> Value {
    let manifest: Value = std::fs::read(dir.join("manifest.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let options = manifest["options_ui"]["page"].as_str().or(manifest["options_page"].as_str());
    let popup = manifest["action"]["default_popup"]
        .as_str()
        .or(manifest["browser_action"]["default_popup"].as_str());
    let mut pages = serde_json::Map::new();
    for (key, page) in [("options", options), ("popup", popup)] {
        if let Some(page) = page.filter(|p| extension_path_ok(p)) {
            pages.insert(key.into(), json!(page.trim_start_matches('/')));
        }
    }
    Value::Object(pages)
}

fn extension_path_ok(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 200
        && !path.contains("..")
        && !path.contains(':')
        && !path.contains('\\')
        && !path.starts_with("//")
}

/// Turns an extension on or off, as its switch on chrome://extensions does.
/// Host configuration only; Chrome's own rules (policies) still apply.
pub async fn set_extension_enabled(ws_url: &str, id: &str, enabled: bool) -> Result<()> {
    anyhow::ensure!(is_extension_id(id), "{id} is not an extension ID");
    let flat = flat::Flat::connect(ws_url).await?;
    let created = flat
        .call(None, "Target.createTarget", json!({"url": "chrome://extensions/", "background": true}))
        .await?;
    let target = created["targetId"].as_str().unwrap_or_default().to_owned();
    let result = async {
        let session = flat.session(&target).await?;
        let source = format!(
            "new Promise((ok, fail) => {{ const go = () => chrome.management.setEnabled({id:?}, {enabled}, () => chrome.runtime.lastError ? fail(new Error(chrome.runtime.lastError.message)) : ok(true)); document.readyState === 'complete' ? go() : addEventListener('load', go); }})"
        );
        let reply = flat
            .call(Some(&session), "Runtime.evaluate", json!({"expression": source, "awaitPromise": true, "returnByValue": true}))
            .await?;
        if let Some(text) = reply["exceptionDetails"]["exception"]["description"].as_str() {
            anyhow::bail!("Chrome did not change the extension {id}: {text}");
        }
        Ok(())
    }
    .await;
    let _ = flat.call(None, "Target.closeTarget", json!({"targetId": target})).await;
    result
}

/// Bounded JSON for errors that reach a script or a result.
pub fn op_error_json(error: &OpError) -> Value {
    json!({"reason": error.reason(), "message": error.to_string()})
}
