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
    ("snapshot", false),
    ("observe", false),
    ("waitForAny", false),
    ("clickAndObserve", true),
    ("resumeAfterVerification", false),
    ("attach", false),
    ("detach", false),
    ("closeTab", true),
    ("status", false),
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
    /// Only for explicit test configurations; acceptance runs are visible.
    pub headless: bool,
    pub startup_timeout: Duration,
}

impl LaunchOptions {
    pub fn discover() -> Result<Self> {
        Ok(Self {
            executable: chrome::availability()?,
            headless: false,
            startup_timeout: Duration::from_secs(30),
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
    /// Names the persistent profile of this page's browser (status only).
    pub fn set_profile_name(&mut self, name: Option<String>) {
        self.profile_name = name;
    }

    /// The persistent profile this page's browser uses, if any.
    pub fn profile_name(&self) -> Option<&str> {
        self.profile_name.as_deref()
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
        let driver = tokio::time::timeout_at(deadline.into(), cdp::Driver::connect(&ws, target))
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
        })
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
        let chrome = if persistent {
            chrome::ChromeProcess::launch_persistent(&options.executable, options.headless, profile, deadline).await?
        } else {
            chrome::ChromeProcess::launch(&options.executable, options.headless, profile, deadline).await?
        };
        let launched = Instant::now();
        let driver = match tokio::time::timeout_at(
            deadline.into(),
            cdp::Driver::connect(&chrome.ws_url, cdp::Target::Launched),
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
        Ok(Self {
            chrome: Some(chrome),
            driver: Some(driver),
            screenshots,
            shots: 0,
            grants: Grants {
                files_local: true,
                ..Grants::default()
            },
            stats: Stats {
                startup_ms: launched.duration_since(started).as_millis() as u64,
                connect_ms: launched.elapsed().as_millis() as u64,
                ..Stats::default()
            },
            profile_name: None,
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
        self.driver()?
            .enter_frames(&chain, ACTION_TIMEOUT.min(budget))
            .await?;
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
            if element.is_none() && !full {
                return self.driver()?.screenshot(&dir, &name).await;
            }
            return self
                .driver()?
                .screenshot_area(
                    &dir,
                    &name,
                    element.as_ref().map(|s| (s, nth)),
                    full,
                    timeout(ACTION_TIMEOUT)?,
                )
                .await;
        }
        if op == "status" {
            let driver = self.driver()?;
            let (browser, tab) = match driver.ownership {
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
                "browser": browser,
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
                    .select_option(&spec()?, nth, text("value")?, timeout(ACTION_TIMEOUT)?)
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
                driver.wait_for_any(&conds, timeout(Duration::from_secs(10))?).await
            }
            "clickAndObserve" => {
                driver
                    .click_and_observe(&spec()?, nth, args, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "frames" => driver.frames(timeout(Duration::from_secs(10))?).await,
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
            cdp::Ownership::Attached => Err(OpError::NotSent {
                reason: "not_allowed",
                message: "this tab was not opened by this task; browserUse.detach() stops controlling it and leaves it open (nothing was closed)".into(),
            }),
            cdp::Ownership::Tab => Ok(false),
            cdp::Ownership::Browser => {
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

    /// Closes what this host owns: its Chrome (and a temporary profile), or
    /// the tab it opened. An attached page is only detached.
    pub async fn close(mut self) {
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

/// Bounded JSON for errors that reach a script or a result.
pub fn op_error_json(error: &OpError) -> Value {
    json!({"reason": error.reason(), "message": error.to_string()})
}
