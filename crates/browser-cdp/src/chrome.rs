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

/// Host-only override for newly launched Chrome. Off leaves Chrome's own
/// accessibility detection intact. Attached browsers are never reconfigured.
const ACCESSIBILITY_ENV: &str = "DEEPSEEK_CODE_BROWSER_ACCESSIBILITY";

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

/// Imported Linux profiles may already use the desktop keyring. Forcing the
/// basic store on those profiles would make Chrome forget their sign-ins.
fn launch_args(profile: &Path, allow_extensions: bool) -> impl Iterator<Item = &'static str> {
    let system_store = cfg!(target_os = "linux") && profile.join(".use-system-keyring").is_file();
    ARGS.iter().copied().filter(move |arg| match *arg {
        "--disable-extensions" => !allow_extensions,
        "--password-store=basic" => !system_store,
        _ => true,
    })
}

fn force_accessibility(setting: Option<&str>, headless: bool) -> bool {
    let setting = setting.unwrap_or_default().trim().to_ascii_lowercase();
    match setting.as_str() {
        "on" | "true" | "1" => true,
        "off" | "false" | "0" => false,
        // Auto (also unset or unrecognized): expose web content to Linux
        // AT-SPI even when CUA connects after Chrome has already started.
        _ => cfg!(target_os = "linux") && !headless,
    }
}

fn chrome_command(
    executable: &Path,
    headless: bool,
    profile: &Path,
    allow_extensions: bool,
) -> std::process::Command {
    let setting = std::env::var(ACCESSIBILITY_ENV).ok();
    let accessibility = force_accessibility(setting.as_deref(), headless);
    let mut command = std::process::Command::new(executable);
    // Chromium can expose its renderer tree without registering the native
    // ATK bridge when org.a11y.Status.IsEnabled is false. Opt in only this
    // child, respecting explicit desktop overrides and leaving D-Bus alone.
    #[cfg(target_os = "linux")]
    if accessibility
        && !headless
        && std::env::var_os("ACCESSIBILITY_ENABLED").is_none()
        && std::env::var_os("NO_AT_BRIDGE").is_none()
    {
        command.env("ACCESSIBILITY_ENABLED", "1");
    }
    // Extensions only when the host asked for them: then Chrome lets the
    // launching host load unpacked ones over CDP (Extensions.loadUnpacked).
    command
        .args(launch_args(profile, allow_extensions))
        .args(allow_extensions.then_some("--enable-unsafe-extension-debugging"))
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(headless.then_some("--headless=new"))
        .args(accessibility.then_some("--force-renderer-accessibility"))
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Chrome turns D-Bus off, and with it AT-SPI, when nothing names the session
/// bus. A terminal started at boot often lacks the name although the bus is at
/// its usual place in the runtime folder.
#[cfg(target_os = "linux")]
pub fn name_session_bus(command: &mut std::process::Command) {
    let named = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty());
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    if let (false, Some(address)) = (named, runtime.and_then(|dir| bus_in(&dir))) {
        command.env("DBUS_SESSION_BUS_ADDRESS", address);
    }
}

#[cfg(target_os = "linux")]
fn bus_in(runtime: &Path) -> Option<String> {
    use std::os::unix::fs::FileTypeExt;
    let socket = runtime.join("bus");
    let is_socket = std::fs::metadata(&socket).is_ok_and(|m| m.file_type().is_socket());
    (runtime.is_absolute() && is_socket).then(|| format!("unix:path={}", socket.display()))
}

/// An ordinary Chrome for Computer Use: no debugging port, page controls exposed
/// to AT-SPI, and in its own process session so it outlives the host. It reads
/// cookies like [`chrome_command`], so both can use the same profile in turn.
#[cfg(target_os = "linux")]
pub fn desktop_command(
    executable: &Path,
    profile: &Path,
    allow_extensions: bool,
    display: &str,
) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    const KEEP: &[&str] = &[
        "--no-first-run",
        "--no-default-browser-check",
        "--password-store=basic",
        "--disable-extensions",
        "--disable-search-engine-choice-screen",
        "--window-size=1280,900",
    ];
    let mut command = std::process::Command::new(executable);
    command
        .args(launch_args(profile, allow_extensions).filter(|arg| KEEP.contains(arg)))
        .arg("--force-renderer-accessibility")
        // A window behind another keeps its page and its controls up to date.
        .arg("--disable-backgrounding-occluded-windows")
        .arg("--ozone-platform=x11")
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .env("DISPLAY", display)
        .env("ACCESSIBILITY_ENABLED", "1")
        .env_remove("NO_AT_BRIDGE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    name_session_bus(&mut command);
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command
}

/// Executable names searched on `PATH` when the host names none.
const NAMES: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "chrome",
];

/// As [`desktop_command`], through LaunchServices, so that Chrome joins the
/// desktop also from an SSH session, outlives the host and opens behind other
/// windows. The command itself ends at once.
#[cfg(target_os = "macos")]
pub fn desktop_command(
    executable: &Path,
    profile: Option<&Path>,
    allow_extensions: bool,
) -> Result<std::process::Command> {
    const KEEP: &[&str] = &[
        "--no-first-run",
        "--no-default-browser-check",
        "--use-mock-keychain",
        "--disable-extensions",
        "--disable-search-engine-choice-screen",
        "--window-size=1280,900",
    ];
    let bundle = executable
        .ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))
        .with_context(|| format!("{} is not inside an application", executable.display()))?;
    let mut command = std::process::Command::new("/usr/bin/open");
    command.args(["-g", "-n", "-a"]).arg(bundle).arg("--args");
    // The user's own Chrome keeps its settings and extensions.
    if let Some(profile) = profile {
        command
            .args(launch_args(profile, allow_extensions).filter(|arg| KEEP.contains(arg)))
            .arg(format!("--user-data-dir={}", profile.display()));
    }
    command
        .args([
            "--force-renderer-accessibility",
            "--disable-backgrounding-occluded-windows",
            "--new-window",
            "about:blank",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

/// Whether process `pid` was started with `arg`.
#[cfg(target_os = "macos")]
pub fn has_switch(pid: u32, arg: &str) -> bool {
    std::process::Command::new("/bin/ps")
        .args(["-ww", "-o", "command=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|out| has_word(String::from_utf8_lossy(&out.stdout).trim_end(), arg))
}

// `ps` joins the arguments with spaces. Never match a prefix of another one.
#[cfg(target_os = "macos")]
fn has_word(line: &str, arg: &str) -> bool {
    line.match_indices(arg).any(|(at, _)| {
        line[..at].ends_with(' ') && matches!(line[at + arg.len()..].chars().next(), None | Some(' '))
    })
}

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

/// The process of a Chrome on this machine that has `profile` open, read
/// from Chrome's own `SingletonLock` (`host-pid`). A lock left by a Chrome
/// that is gone counts as free; Chrome itself takes such a lock over.
pub fn profile_owner(profile: &Path) -> Option<u32> {
    let target = std::fs::read_link(profile.join("SingletonLock")).ok()?;
    let text = target.to_string_lossy();
    let (host, pid) = text.rsplit_once('-')?;
    let pid: u32 = pid.parse().ok()?;
    let here = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_owned())
        .unwrap_or_default();
    if !here.is_empty() && host != here {
        // Another machine's Chrome (a shared folder): treat it as in use.
        return Some(pid);
    }
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only checks that the process exists.
        let alive = unsafe { libc::kill(pid as i32, 0) } == 0
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        (alive && !ended(pid)).then_some(pid)
    }
    #[cfg(not(unix))]
    {
        Some(pid)
    }
}

/// Whether `pid` has exited and only waits for its parent to collect it. A
/// restart replaces the dcl process in place, so a Chrome it had started stays
/// its child but nobody waits for it any more: signal 0 still succeeds.
#[cfg(unix)]
fn ended(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        // The name in brackets can itself contain brackets and spaces.
        stat.rsplit_once(')')
            .is_some_and(|(_, rest)| matches!(rest.trim_start().chars().next(), Some('Z' | 'X')))
    })
}

/// One running Chrome and the private profile it owns.
pub struct ChromeProcess {
    child: std::process::Child,
    profile: Option<PathBuf>,
    /// A persistent profile stays when Chrome ends.
    keep: bool,
    pub(crate) ws_url: String,
    pub(crate) pid: u32,
}

/// Chrome is started from one thread that lives as long as the process, so
/// Linux's parent-death signal ends Chrome when dcl itself ends, even if it
/// is killed. (The signal follows the thread that forked, not the process.)
fn spawn(mut command: std::process::Command) -> std::io::Result<std::process::Child> {
    type Job = (
        std::process::Command,
        std::sync::mpsc::Sender<std::io::Result<std::process::Child>>,
    );
    static LAUNCHER: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<Job>>> =
        std::sync::OnceLock::new();
    let sender = LAUNCHER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("browser-launcher".into())
            .spawn(move || {
                for (mut command, reply) in rx {
                    let _ = reply.send(command.spawn());
                }
            })
            .expect("browser launcher thread");
        std::sync::Mutex::new(tx)
    });
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: prctl and getppid are async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
    }
    let (reply, answer) = std::sync::mpsc::channel();
    sender
        .lock()
        .unwrap()
        .send((command, reply))
        .map_err(|_| std::io::Error::other("launcher stopped"))?;
    answer
        .recv()
        .map_err(|_| std::io::Error::other("launcher stopped"))?
}

impl ChromeProcess {
    /// Starts Chrome with a fresh temporary profile owned by this task.
    pub async fn launch(
        executable: &Path,
        headless: bool,
        profile: PathBuf,
        deadline: Instant,
    ) -> Result<Self> {
        Self::start(executable, headless, profile, deadline, false, false, None).await
    }

    /// Starts Chrome without deleting the profile or taking over another browser's lock.
    pub async fn launch_persistent(
        executable: &Path,
        headless: bool,
        profile: PathBuf,
        deadline: Instant,
        allow_extensions: bool,
    ) -> Result<Self> {
        Self::start(executable, headless, profile, deadline, true, allow_extensions, None).await
    }

    pub(crate) async fn start(
        executable: &Path,
        headless: bool,
        profile: PathBuf,
        deadline: Instant,
        keep: bool,
        allow_extensions: bool,
        display: Option<&str>,
    ) -> Result<Self> {
        availability()?;
        if keep {
            if let Some(pid) = profile_owner(&profile) {
                bail!("PROFILE_BUSY: this profile is open in another Chrome (process {pid}); close that browser or use another profile");
            }
            let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
        }
        if profile.exists() && !keep {
            std::fs::remove_dir_all(&profile)
                .context("Cannot remove the previous native Browser profile")?;
        }
        std::fs::create_dir_all(&profile).context("Cannot create a private Chrome profile")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o700))?;
        }
        let mut command = chrome_command(executable, headless, &profile, allow_extensions);
        if let Some(display) = display {
            command.env("DISPLAY", display).env_remove("WAYLAND_DISPLAY");
            command.arg("--ozone-platform=x11");
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let child =
            spawn(command).with_context(|| format!("Cannot start {}", executable.display()))?;
        let pid = child.id();
        let mut process = Self {
            child,
            profile: Some(profile),
            keep,
            ws_url: String::new(),
            pid,
        };
        match process.wait_for_port(deadline).await {
            Ok(url) => process.ws_url = url,
            Err(error) => {
                process.shutdown().await;
                return Err(error);
            }
        }
        Ok(process)
    }

    async fn wait_for_port(&mut self, deadline: Instant) -> Result<String> {
        let file = self.profile.as_ref().unwrap().join("DevToolsActivePort");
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

    /// Ends the whole process group and removes the private profile. A
    /// persistent profile is kept, and Chrome gets a moment to finish its
    /// own clean exit (started by Browser.close) so sign-ins reach the disk.
    pub async fn shutdown(mut self) {
        if self.keep {
            for _ in 0..100 {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        self.kill_group();
        for _ in 0..100 {
            if !matches!(self.child.try_wait(), Ok(None)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Some(profile) = self.profile.take() {
            if self.keep {
                return;
            }
            // Chrome's helpers can still hold files for a moment after the main process exits.
            for _ in 0..40 {
                if std::fs::remove_dir_all(&profile).is_ok() || !profile.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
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
        let _ = self.child.kill();
    }
}

impl Drop for ChromeProcess {
    fn drop(&mut self) {
        if self.profile.is_some() {
            self.kill_group();
            let _ = self.child.try_wait();
        }
    }
}

/// Starts a Chrome that outlives this process (for `browser-use start`): its
/// own session, no death signal, the given persistent profile. Returns its
/// pid (also its process group) and loopback WebSocket address. Never as
/// root, never without the sandbox. End it with [`stop_detached`].
#[cfg(unix)]
pub fn launch_detached(
    executable: &Path,
    headless: bool,
    profile: &Path,
    allow_extensions: bool,
    timeout: Duration,
) -> Result<(u32, String)> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    availability()?;
    std::fs::create_dir_all(profile).context("Cannot create the Chrome profile")?;
    std::fs::set_permissions(profile, std::fs::Permissions::from_mode(0o700))?;
    let port_file = profile.join("DevToolsActivePort");
    let _ = std::fs::remove_file(&port_file);
    let mut command = chrome_command(executable, headless, profile, allow_extensions);
    // SAFETY: setsid is async-signal-safe and only detaches the child.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("Cannot start {}", executable.display()))?;
    let pid = child.id();
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            bail!("Chrome exited during startup ({status}). On Linux check that its sandbox can start and that a display is available");
        }
        if let Some(url) = std::fs::read_to_string(&port_file)
            .ok()
            .and_then(|t| parse_active_port(&t))
        {
            return Ok((pid, url));
        }
        if Instant::now() >= deadline {
            // SAFETY: the group was created for this child alone by setsid.
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
            let _ = child.wait();
            bail!("Chrome did not open its debugging port in time");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Whether `pid` is a Chrome using `profile` (guards against a reused pid).
#[cfg(target_os = "linux")]
pub fn is_detached_chrome(pid: u32, profile: &Path) -> bool {
    has_switch(pid, &format!("--user-data-dir={}", profile.display()))
}

#[cfg(target_os = "linux")]
pub fn has_switch(pid: u32, arg: &str) -> bool {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .is_ok_and(|cmd| matches_switch(&cmd, arg.as_bytes()))
}

// Chrome rewrites argv to a single space-separated process title on Linux.
// Keep spaces inside paths, but never match a prefix of a different profile.
#[cfg(target_os = "linux")]
fn matches_switch(cmd: &[u8], arg: &[u8]) -> bool {
    let mut args = cmd.split(|&b| b == 0);
    let title = args.next().unwrap_or_default();
    if args.clone().any(|item| !item.is_empty()) {
        return args.any(|item| item == arg);
    }
    title.iter().enumerate().any(|(i, &b)| {
        b == b' ' && title[i + 1..].strip_prefix(arg)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with(b" "))
    })
}

#[cfg(all(unix, not(target_os = "linux")))]
pub fn is_detached_chrome(pid: u32, _profile: &Path) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// Ends a Chrome from [`launch_detached`]: asks it to quit, then kills its
/// whole process group. Only when it is still that Chrome.
#[cfg(unix)]
pub fn stop_detached(pid: u32, profile: &Path) {
    if !is_detached_chrome(pid, profile) {
        return;
    }
    // SAFETY: the group belongs to the Chrome this command started (checked above).
    unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
    for _ in 0..60 {
        if !is_detached_chrome(pid, profile) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: as above.
    unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
}

/// `DevToolsActivePort` holds the port and the browser target path. Only a
/// loopback WebSocket address built from those two lines is accepted.
pub fn parse_active_port(text: &str) -> Option<String> {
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

    #[cfg(target_os = "linux")]
    #[test]
    fn the_session_bus_is_found_only_as_a_socket_in_the_runtime_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(bus_in(dir.path()), None);
        std::fs::write(dir.path().join("bus"), "").unwrap();
        assert_eq!(bus_in(dir.path()), None);
        std::fs::remove_file(dir.path().join("bus")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(dir.path().join("bus")).unwrap();
        let expected = format!("unix:path={}/bus", dir.path().display());
        assert_eq!(bus_in(dir.path()), Some(expected));
        assert_eq!(bus_in(Path::new("relative")), None);
    }

    /// After a restart the old Chrome is an uncollected child: its lock must
    /// not keep the profile busy, while a running owner still does.
    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_chrome_has_no_debugging_port_and_shares_the_cookie_store() {
        let dir = tempfile::tempdir().unwrap();
        let args = |extensions| {
            desktop_command(Path::new("/chrome"), dir.path(), extensions, ":77")
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let plain = args(false);
        assert!(!plain.iter().any(|a| a.contains("debugging") || a.contains("no-sandbox")));
        for arg in ["--force-renderer-accessibility", "--disable-backgrounding-occluded-windows", "--password-store=basic", "--disable-extensions"] {
            assert!(plain.iter().any(|a| a == arg), "{arg}");
        }
        std::fs::write(dir.path().join(".use-system-keyring"), "").unwrap();
        let system = args(true);
        assert!(!system.iter().any(|a| a.contains("password-store") || a == "--disable-extensions"));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn an_exited_uncollected_chrome_frees_its_profile() {
        let dir = tempfile::tempdir().unwrap();
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let pid = child.id();
        std::os::unix::fs::symlink(
            format!("{}-{pid}", host.trim()),
            dir.path().join("SingletonLock"),
        )
        .unwrap();
        assert_eq!(profile_owner(dir.path()), Some(pid));
        child.kill().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ended(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: signal 0 only checks that the process entry still exists.
        assert_eq!(unsafe { libc::kill(pid as i32, 0) }, 0);
        assert_eq!(profile_owner(dir.path()), None);
        child.wait().unwrap();
    }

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
    #[cfg(target_os = "linux")]
    fn chrome_switches_survive_process_title_changes() {
        for cmd in [
            &b"chrome\0--user-data-dir=/a b/work\0--disable-extensions\0"[..],
            &b"chrome --user-data-dir=/a b/work --disable-extensions\0\0"[..],
        ] {
            assert!(matches_switch(cmd, b"--user-data-dir=/a b/work"));
            assert!(!matches_switch(cmd, b"--user-data-dir=/a b/wor"));
            assert!(matches_switch(cmd, b"--disable-extensions"));
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn imported_profiles_keep_their_password_store() {
        let dir = tempfile::tempdir().unwrap();
        let args = || launch_args(dir.path(), false).collect::<Vec<_>>();
        assert!(args().contains(&"--password-store=basic"));
        std::fs::write(dir.path().join(".use-system-keyring"), "").unwrap();
        assert!(!args().contains(&"--password-store=basic"));
        assert!(args().contains(&"--disable-extensions"));
    }

    #[test]
    fn accessibility_auto_is_only_for_visible_linux_chrome() {
        for setting in [None, Some("auto"), Some(""), Some("--no-sandbox")] {
            assert_eq!(
                force_accessibility(setting, false),
                cfg!(target_os = "linux")
            );
            assert!(!force_accessibility(setting, true));
        }
    }

    #[test]
    fn accessibility_override_is_independent_of_display_mode() {
        for headless in [false, true] {
            for setting in [" on ", "TRUE", "1"] {
                assert!(force_accessibility(Some(setting), headless));
            }
            for setting in ["OFF", "false", "0"] {
                assert!(!force_accessibility(Some(setting), headless));
            }
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn visible_linux_browser_opts_in_to_atk_without_changing_the_desktop() {
        let inherited = std::env::var_os("ACCESSIBILITY_ENABLED");
        let setting = std::env::var(ACCESSIBILITY_ENV).ok();
        for headless in [false, true] {
            let command =
                chrome_command(Path::new("chrome"), headless, Path::new("profile"), false);
            let override_value = command
                .get_envs()
                .find(|(name, _)| *name == "ACCESSIBILITY_ENABLED")
                .map(|(_, value)| value);
            let should_enable = !headless
                && force_accessibility(setting.as_deref(), headless)
                && inherited.is_none()
                && std::env::var_os("NO_AT_BRIDGE").is_none();
            assert_eq!(override_value, should_enable.then_some(Some("1".as_ref())));
            assert_eq!(std::env::var_os("ACCESSIBILITY_ENABLED"), inherited);
        }
    }

    #[test]
    fn launch_arguments_keep_the_sandbox_and_a_loopback_port() {
        let setting = std::env::var(ACCESSIBILITY_ENV).ok();
        for headless in [false, true] {
            let command =
                chrome_command(Path::new("chrome"), headless, Path::new("profile"), false);
            let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
            assert!(!args
                .iter()
                .any(|a| a.contains("no-sandbox") || a.contains("remote-allow-origins")));
            assert!(args.contains(&"--remote-debugging-port=0"));
            assert!(args.contains(&"--remote-debugging-address=127.0.0.1"));
            assert_eq!(args.contains(&"--headless=new"), headless);
            assert_eq!(
                args.contains(&"--force-renderer-accessibility"),
                force_accessibility(setting.as_deref(), headless)
            );
        }
    }
}
