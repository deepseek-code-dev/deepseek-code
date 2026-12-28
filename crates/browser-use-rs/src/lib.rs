//! Native Browser for DeepSeek Code.
//!
//! ```text
//! model code ─▶ QuickJS (restricted prelude) ─▶ Rust operations ─▶ CDP ─▶ owned Chrome
//! ```
//!
//! No Node.js, Java, Python, dsb or MCP browser service takes part. The host
//! launches Chrome itself with its sandbox, a private profile and a loopback
//! debugging port, and only the operations in [`OPERATIONS`] reach the page.

mod cdp;
pub mod chrome;
mod page;
pub mod script;
pub mod session;

pub use cdp::Notice;
pub use page::{redact_url, OpError, ACTION_TIMEOUT, NAVIGATION_TIMEOUT, PAGE_CALL_LIMIT};

use anyhow::Result;
use serde_json::{json, Value};
use std::path::PathBuf;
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
    ("textContent", false),
    ("count", false),
    ("waitFor", false),
    ("screenshot", false),
    ("getBrowserState", false),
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

/// One owned Chrome with its controlled page.
pub struct OwnedPage {
    chrome: Option<chrome::ChromeProcess>,
    driver: Option<cdp::Driver>,
    screenshots: PathBuf,
    shots: u32,
}

impl OwnedPage {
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
        let driver =
            match tokio::time::timeout_at(deadline.into(), cdp::Driver::connect(&chrome.ws_url))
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
        })
    }

    pub fn pid(&self) -> Option<u32> {
        self.chrome.as_ref().map(|c| c.pid)
    }

    /// Whether the process and its connection are still there.
    pub fn alive(&mut self) -> bool {
        self.driver.as_ref().is_some_and(cdp::Driver::connected)
            && self.chrome.as_mut().is_some_and(|c| c.is_running())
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
        if op == "screenshot" {
            self.shots += 1;
            let name = format!("shot-{}-{}.png", std::process::id(), self.shots);
            let dir = self.screenshots.clone();
            return self.driver()?.screenshot(&dir, &name).await;
        }
        let driver = self.driver()?;
        match op {
            "goto" => {
                driver
                    .goto(text("url")?, timeout(NAVIGATION_TIMEOUT)?)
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
            "click" => {
                driver
                    .click(text("selector")?, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "fill" => {
                driver
                    .fill(text("selector")?, text("value")?, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "textContent" => {
                driver
                    .text_content(text("selector")?, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "count" => driver.count(text("selector")?).await,
            "waitFor" => {
                let state = args["state"].as_str().unwrap_or("visible");
                driver
                    .wait_for(text("selector")?, state, timeout(ACTION_TIMEOUT)?)
                    .await
            }
            "getBrowserState" => driver.browser_state(args["includeElements"] == true).await,
            _ => Err(OpError::NotSent {
                reason: "unsupported",
                message: format!("{op} is not supported by the native Browser"),
            }),
        }
    }

    /// Closes the page, the owned Chrome and its private profile.
    pub async fn close(mut self) {
        if let Some(driver) = self.driver.take() {
            driver.close().await;
        }
        if let Some(chrome) = self.chrome.take() {
            chrome.shutdown().await;
        }
    }
}

/// Bounded JSON for errors that reach a script or a result.
pub fn op_error_json(error: &OpError) -> Value {
    json!({"reason": error.reason(), "message": error.to_string()})
}
