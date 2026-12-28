//! The native CDP driver of DeepSeek Code's Browser.
//!
//! It either launches a Chrome that this host owns (sandboxed, private
//! profile, loopback debugging port) or attaches to a browser that someone
//! else runs, locally or on a remote Windows or Linux host, through an
//! endpoint from the host's configuration. Only the operations in
//! [`OPERATIONS`] reach the page; nothing accepts a CDP method or an address
//! from a script.

mod cdp;
pub mod chrome;
pub mod connect;
mod page;

pub use cdp::Notice;
pub use connect::{Endpoint, TargetChoice};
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
    ("targets", false),
    ("resumeAfterVerification", false),
    ("attach", false),
];

pub fn may_change_page(op: &str) -> bool {
    OPERATIONS
        .iter()
        .any(|(name, changes)| *name == op && *changes)
}

/// What the host, never a script, allows beyond the defaults.
#[derive(Clone, Debug, Default)]
pub struct Grants {
    /// Files inside this folder may be put into a page's file inputs.
    pub upload_dir: Option<PathBuf>,
    /// IDs of extensions whose `chrome-extension://` pages may be opened.
    pub extensions: Vec<String>,
}

/// At most this many files go into one file input.
pub const MAX_UPLOAD_FILES: usize = 32;

/// Whether `id` looks like a Chrome extension ID (32 letters a-p).
pub fn is_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

impl Grants {
    /// The files a script named, resolved inside the upload folder. Relative
    /// names are taken from that folder; nothing may leave it, through `..`
    /// or a link.
    pub fn upload_files(&self, wanted: &Value) -> Result<Vec<PathBuf>, OpError> {
        let not_sent = |reason: &'static str, message: String| OpError::NotSent { reason, message };
        let dir = self.upload_dir.as_ref().ok_or_else(|| {
            not_sent(
                "uploads_off",
                "file uploads are off: the host has allowed no upload folder (for the browser-use command: --upload-dir DIR)".into(),
            )
        })?;
        let root = dir
            .canonicalize()
            .map_err(|_| not_sent("uploads_off", "the upload folder is missing".into()))?;
        let names: Vec<&str> = match wanted {
            Value::String(name) => vec![name.as_str()],
            Value::Array(list) => list
                .iter()
                .map(|v| v.as_str())
                .collect::<Option<_>>()
                .ok_or_else(|| {
                    not_sent(
                        "invalid_argument",
                        "setInputFiles takes file names (strings)".into(),
                    )
                })?,
            _ => {
                return Err(not_sent(
                    "invalid_argument",
                    "setInputFiles takes a file name or a list of them".into(),
                ))
            }
        };
        if names.len() > MAX_UPLOAD_FILES {
            return Err(not_sent(
                "invalid_argument",
                format!("at most {MAX_UPLOAD_FILES} files"),
            ));
        }
        names
            .into_iter()
            .map(|name| {
                let shown = page::bounded(name, 120);
                let path = Path::new(name);
                let joined = if path.is_absolute() {
                    path.to_owned()
                } else {
                    root.join(path)
                };
                let real = joined.canonicalize().map_err(|_| {
                    not_sent(
                        "file_not_found",
                        format!("{shown:?} is not a file in the upload folder"),
                    )
                })?;
                if !real.starts_with(&root) {
                    return Err(not_sent(
                        "outside_upload_dir",
                        format!("{shown:?} is outside the upload folder the host allowed"),
                    ));
                }
                if !real.is_file() {
                    return Err(not_sent(
                        "file_not_found",
                        format!("{shown:?} is not a file"),
                    ));
                }
                Ok(real)
            })
            .collect()
    }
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
}

impl ControlledPage {
    /// What the host allows this page beyond the defaults.
    pub fn set_grants(&mut self, grants: Grants) {
        self.grants = grants;
    }

    pub async fn open(source: &PageSource, screenshots: PathBuf) -> Result<Self> {
        match source {
            PageSource::Launch { options, profile } => {
                Self::launch(options, profile.clone(), screenshots).await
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
        })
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
        let deadline = Instant::now() + options.startup_timeout;
        let chrome =
            chrome::ChromeProcess::launch(&options.executable, options.headless, profile, deadline)
                .await?;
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
            grants: Grants::default(),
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
    pub async fn run(
        &mut self,
        op: &str,
        args: &Value,
        budget: Duration,
    ) -> Result<Value, OpError> {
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
        let driver = self.driver()?;
        match op {
            "targets" => driver.targets().await.map_err(|e| OpError::Failed {
                reason: "cdp_error",
                message: format!("{e:#}"),
            }),
            "goto" => {
                driver
                    .goto(
                        text("url")?,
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
                    .set_input_files(&spec()?, nth, &files, timeout(ACTION_TIMEOUT)?)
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

    /// Closes what this host owns: its Chrome and private profile, or the tab
    /// it opened. An attached page is only detached.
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

#[cfg(test)]
mod grant_tests {
    use super::*;

    fn reason(result: Result<Vec<PathBuf>, OpError>) -> &'static str {
        result.unwrap_err().reason()
    }

    #[test]
    fn uploads_stay_inside_the_host_folder() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), "a").unwrap();
        std::fs::create_dir(root.path().join("sub")).unwrap();
        std::fs::write(root.path().join("sub/b.txt"), "b").unwrap();
        std::fs::write(outside.path().join("s.txt"), "s").unwrap();
        let none = Grants::default();
        assert_eq!(reason(none.upload_files(&json!("a.txt"))), "uploads_off");
        let grants = Grants {
            upload_dir: Some(root.path().to_owned()),
            extensions: vec![],
        };
        let real = root.path().canonicalize().unwrap();
        assert_eq!(
            grants.upload_files(&json!(["a.txt", "sub/b.txt"])).unwrap(),
            vec![real.join("a.txt"), real.join("sub/b.txt")]
        );
        let absolute = real.join("a.txt");
        assert_eq!(
            grants
                .upload_files(&json!(absolute.to_str().unwrap()))
                .unwrap(),
            vec![absolute]
        );
        let escape = format!(
            "../{}/s.txt",
            outside.path().file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(
            reason(grants.upload_files(&json!(escape))),
            "outside_upload_dir"
        );
        let other = outside.path().join("s.txt");
        assert_eq!(
            reason(grants.upload_files(&json!(other.to_str().unwrap()))),
            "outside_upload_dir"
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&other, root.path().join("link.txt")).unwrap();
            assert_eq!(
                reason(grants.upload_files(&json!("link.txt"))),
                "outside_upload_dir"
            );
        }
        assert_eq!(
            reason(grants.upload_files(&json!("missing.txt"))),
            "file_not_found"
        );
        assert_eq!(reason(grants.upload_files(&json!("sub"))), "file_not_found");
        assert_eq!(reason(grants.upload_files(&json!([1]))), "invalid_argument");
        let many: Vec<&str> = vec!["a.txt"; MAX_UPLOAD_FILES + 1];
        assert_eq!(
            reason(grants.upload_files(&json!(many))),
            "invalid_argument"
        );
    }

    #[test]
    fn extension_ids_are_32_letters_a_to_p() {
        assert!(is_extension_id("nidmcfeadaipnblkkddjmlnjjmhffkea"));
        assert!(!is_extension_id("nidmcfeadaipnblkkddjmlnjjmhffkez"));
        assert!(!is_extension_id("abc"));
    }
}
