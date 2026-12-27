//! Finding, launching and stopping the Chrome that a native Browser owns.
//!
//! The host, never the model, chooses the executable. Chrome runs with its
//! sandbox, a fresh private profile and a debugging port picked by Chrome on
//! the loopback interface. The WebSocket address comes from the
//! `DevToolsActivePort` file inside that private profile, so no HTTP discovery,
//! proxy or redirect is involved and no other Chrome can be picked up.

use anyhow::{bail, ensure, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// Trusted host setting that names the Chrome executable. Never read from
/// model input, page content or project files.
pub const CHROME_ENV: &str = "DEEPSEEK_CODE_BROWSER_CHROME";

/// Switches that keep a private automation profile quiet and predictable.
/// Never `--no-sandbox`, never a fixed debugging port, never a remote address.
const ARGS: &[&str] = &[
    "--remote-debugging-port=0",
    "--remote-debugging-address=127.0.0.1",
    "--no-first-run",
    "--no-default-browser-check",
    "--password-store=basic",
    "--use-mock-keychain",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-default-apps",
    "--disable-sync",
    "--disable-extensions",
    "--disable-breakpad",
    "--disable-client-side-phishing-detection",
    "--disable-domain-reliability",
    "--disable-crash-reporter",
    "--metrics-recording-only",
    "--no-pings",
    "--disable-search-engine-choice-screen",
    "--no-service-autorun",
    "--disable-features=Translate,OptimizationHints,OptimizationGuideModelDownloading,MediaRouter,DialMediaRouteProvider,AutofillServerCommunication,CertificateTransparencyComponentUpdater,InterestFeedContentSuggestions,PrivacySandboxSettings4,SafeBrowsingRealTimeUrlLookup",
    "--safebrowsing-disable-auto-update",
    "--window-size=1280,900",
];

/// Executable names searched on `PATH` when the host names none.
const NAMES: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "chrome",
];

/// Locates Chrome without starting it. Only the host's environment and fixed
/// system locations count.
pub fn find_executable() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(CHROME_ENV).filter(|p| !p.is_empty()) {
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute() && path.is_file(),
            "{CHROME_ENV} must name an existing Chrome executable by absolute path"
        );
        return Ok(path);
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths).filter(|d| d.is_absolute()) {
            for name in NAMES {
                candidates.push(dir.join(if cfg!(windows) {
                    format!("{name}.exe")
                } else {
                    (*name).to_owned()
                }));
            }
        }
    }
    if cfg!(target_os = "macos") {
        candidates.push("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into());
        candidates.push("/Applications/Chromium.app/Contents/MacOS/Chromium".into());
    }
    if cfg!(windows) {
        for key in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
            if let Some(root) = std::env::var_os(key) {
                candidates.push(PathBuf::from(root).join("Google/Chrome/Application/chrome.exe"));
            }
        }
    }
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .context("No Chrome or Chromium found. Install Chrome, or have the host set DEEPSEEK_CODE_BROWSER_CHROME")
}

/// Whether the native Browser can run here, without starting anything.
pub fn availability() -> Result<PathBuf> {
    #[cfg(unix)]
    ensure!(
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() } != 0,
        "Chrome cannot start its sandbox as root, and the native Browser never adds --no-sandbox. Run dcl as a normal user"
    );
    find_executable()
}

/// One running Chrome and the private profile it owns.
pub struct ChromeProcess {
    child: tokio::process::Child,
    profile: Option<tempfile::TempDir>,
    pub(crate) ws_url: String,
    pub(crate) pid: u32,
}

impl ChromeProcess {
    /// Starts a visible (or, for explicit tests, headless) Chrome.
    pub async fn launch(executable: &Path, headless: bool, deadline: Instant) -> Result<Self> {
        availability()?;
        let profile = tempfile::Builder::new()
            .prefix("dcl-browser-")
            .tempdir()
            .context("Cannot create a private Chrome profile")?;
        let mut command = tokio::process::Command::new(executable);
        command
            .args(ARGS)
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .args(headless.then_some("--headless=new"))
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let child = command
            .spawn()
            .with_context(|| format!("Cannot start {}", executable.display()))?;
        let pid = child.id().context("Chrome exited at once")?;
        let mut process = Self {
            child,
            profile: Some(profile),
            ws_url: String::new(),
            pid,
        };
        process.ws_url = process.wait_for_port(deadline).await?;
        Ok(process)
    }

    async fn wait_for_port(&mut self, deadline: Instant) -> Result<String> {
        let file = self
            .profile
            .as_ref()
            .unwrap()
            .path()
            .join("DevToolsActivePort");
        loop {
            if let Some(status) = self.child.try_wait()? {
                bail!("Chrome exited during startup ({status}). On Linux check that its sandbox can start and that a display is available");
            }
            if let Ok(text) = std::fs::read_to_string(&file) {
                if let Some(url) = parse_active_port(&text) {
                    return Ok(url);
                }
            }
            ensure!(
                Instant::now() < deadline,
                "Chrome did not open its debugging port in time"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Ends the whole process group and removes the private profile.
    pub async fn shutdown(mut self) {
        self.kill_group();
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
        if let Some(profile) = self.profile.take() {
            // Chrome's helpers can still hold files for a moment after the main process exits.
            for _ in 0..20 {
                if std::fs::remove_dir_all(profile.path()).is_ok() || !profile.path().exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let _ = profile.close();
        }
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn kill_group(&mut self) {
        #[cfg(unix)]
        // SAFETY: the group was created for this child alone by `process_group(0)`.
        unsafe {
            libc::kill(-(self.pid as i32), libc::SIGKILL);
        }
        let _ = self.child.start_kill();
    }
}

impl Drop for ChromeProcess {
    fn drop(&mut self) {
        if self.profile.is_some() {
            self.kill_group();
        }
    }
}

/// `DevToolsActivePort` holds the port and the browser target path. Only a
/// loopback WebSocket address built from those two lines is accepted.
pub(crate) fn parse_active_port(text: &str) -> Option<String> {
    let mut lines = text.lines();
    let port: u16 = lines.next()?.trim().parse().ok().filter(|p| *p != 0)?;
    let path = lines.next()?.trim();
    let valid = path.starts_with("/devtools/browser/")
        && path[18..]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b'-')
        && path.len() > 18;
    valid.then(|| format!("ws://127.0.0.1:{port}{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_port_accepts_only_a_loopback_browser_target() {
        assert_eq!(
            parse_active_port("41234\n/devtools/browser/0b5e-9f\n").as_deref(),
            Some("ws://127.0.0.1:41234/devtools/browser/0b5e-9f")
        );
        assert!(parse_active_port("0\n/devtools/browser/ab\n").is_none());
        assert!(parse_active_port("80\n/devtools/page/ab\n").is_none());
        assert!(parse_active_port("80\n/devtools/browser/@evil.test/x\n").is_none());
        assert!(parse_active_port("80\n").is_none());
    }

    #[test]
    fn launch_arguments_keep_the_sandbox_and_a_loopback_port() {
        assert!(!ARGS
            .iter()
            .any(|a| a.contains("no-sandbox") || a.contains("remote-allow-origins")));
        assert!(ARGS.contains(&"--remote-debugging-port=0"));
        assert!(ARGS.contains(&"--remote-debugging-address=127.0.0.1"));
    }
}
