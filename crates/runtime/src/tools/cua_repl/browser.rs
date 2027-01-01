//! `cua.openBrowser()`: an ordinary Chrome for Computer Use, on the profiles
//! the Browser tool and browser-use share. It has no debugging port, exposes
//! page controls to accessibility, and stays open when dcl ends or restarts.

use anyhow::{bail, ensure, Context, Result};
use browser_use_rs::chrome;
use browser_use_rs::session::{self, ProfileChoice};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// Profile locks this process holds while their Chrome runs.
static OPEN: Mutex<Option<HashMap<PathBuf, File>>> = Mutex::new(None);

/// `computerUse.browser.profile` in the user's settings.json. Project settings
/// never choose a profile, because it holds the user's sign-ins.
pub(super) fn configured_profile(root: &Path) -> Result<Option<String>> {
    let settings = crate::services::shell_settings::document(root)?;
    match &settings["computerUse"]["browser"]["profile"] {
        Value::Null => Ok(None),
        Value::String(name) => Ok(Some(name.clone())),
        _ => bail!("computerUse.browser.profile in settings.json must be a string"),
    }
}

/// The profile name for the user's everyday Chrome.
pub(super) const SYSTEM: &str = "system";

/// The installed browser and the folder it uses when started from the desktop.
pub(super) fn system_profile() -> Result<(PathBuf, PathBuf)> {
    let executable = chrome::availability()?;
    #[cfg(target_os = "macos")]
    {
        let home = dirs::home_dir().context("No home folder")?;
        let chromium = executable.ends_with("Chromium");
        let dir = home.join("Library/Application Support").join(if chromium {
            "Chromium"
        } else {
            "Google/Chrome"
        });
        Ok((executable, dir))
    }
    #[cfg(target_os = "linux")]
    {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))
        .context("No home folder")?;
    let name = executable.file_name().unwrap_or_default().to_string_lossy();
    let dir = config.join(if name.contains("chromium") {
        "chromium"
    } else {
        "google-chrome"
    });
    Ok((executable, dir))
    }
}

/// Starts the user's Chrome, which must not be running, behind other windows.
#[cfg(target_os = "macos")]
pub(super) fn open_system_window(executable: &Path) -> Result<()> {
    run_open(chrome::desktop_command(executable, None, true)?)
}

#[cfg(target_os = "macos")]
fn run_open(mut command: std::process::Command) -> Result<()> {
    let status = command.status().context("Cannot run open")?;
    ensure!(status.success(), "macOS did not start Chrome ({status})");
    Ok(())
}

/// Opens a window as the desktop launcher would. A Chrome that is already
/// running takes the request over and this process ends at once.
#[cfg(target_os = "linux")]
pub(super) fn open_system_window(executable: &Path, display: &str) -> Result<()> {
    start_system(executable, display, &["--new-window", "about:blank"])
}

#[cfg(target_os = "linux")]
const ACCESSIBLE: &str = "--force-renderer-accessibility";

/// Ends the user's Chrome and starts it again with readable pages and its tabs.
/// Chrome is asked to quit, never killed, and only when this can help.
#[cfg(target_os = "linux")]
pub(super) fn restart_system(executable: &Path, dir: &Path, pid: u32, display: &str) -> Result<()> {
    ensure!(
        !chrome::has_switch(pid, ACCESSIBLE),
        "This Chrome already runs with accessibility on, so a restart would not help; nothing was closed"
    );
    // SAFETY: `pid` holds the lock of the user's own Chrome folder.
    ensure!(unsafe { libc::kill(pid as i32, libc::SIGTERM) } == 0, "Chrome could not be asked to quit");
    let start = std::time::Instant::now();
    while chrome::profile_owner(dir).is_some() {
        ensure!(
            start.elapsed() < Duration::from_secs(20),
            "Chrome was asked to quit but is still running; ask the user to close it"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    start_system(executable, display, &["--restore-last-session"])
}

#[cfg(target_os = "linux")]
fn start_system(executable: &Path, display: &str, args: &[&str]) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new(executable);
    chrome::name_session_bus(&mut command);
    let mut child = command
        .args([ACCESSIBLE, "--disable-backgrounding-occluded-windows"])
        .args(args)
        .env("DISPLAY", display)
        .env("ACCESSIBILITY_ENABLED", "1")
        .env_remove("NO_AT_BRIDGE")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("Cannot start {}", executable.display()))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Starts Chrome on `profile`, or finds the one already running for Computer
/// Use. Returns its process ID and whether it was running.
pub(super) fn open(root: &Path, profile: &str, display: &str) -> Result<(u32, bool)> {
    let ProfileChoice::Named(name) = ProfileChoice::parse(profile)? else {
        bail!("openBrowser needs a named profile, not \"temporary\"");
    };
    let mut open = OPEN.lock().unwrap();
    let open = open.get_or_insert_default();
    let dir = root.join(&name);
    let busy = || anyhow::anyhow!(session::profile_busy_message(root, &name));
    let running = chrome::profile_owner(&dir);
    if let (Some(pid), true) = (running, open.contains_key(&dir)) {
        return Ok((pid, true));
    }
    // The entry of a Chrome that has just ended is dropped by its watcher.
    open.remove(&dir);
    if let Some(pid) = running {
        // Left open by an earlier dcl process. A Browser session's Chrome has a
        // debugging port and belongs to that session.
        let ours = chrome::is_detached_chrome(pid, &dir)
            && chrome::has_switch(pid, "--force-renderer-accessibility")
            && !chrome::has_switch(pid, "--remote-debugging-port=0");
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join(format!("{name}.lock")))?;
        ensure!(ours && lock.try_lock().is_ok(), busy());
        open.insert(dir.clone(), lock);
        watch(dir, None);
        return Ok((pid, true));
    }
    let executable = chrome::availability()?;
    let lock = session::lock_profile(root, &name)?;
    let extensions = root.join(format!("{name}.extensions.json")).is_file();
    #[cfg(target_os = "macos")]
    {
        let _ = display;
        run_open(chrome::desktop_command(&executable, Some(&dir), extensions)?)?;
        let start = std::time::Instant::now();
        loop {
            if let Some(pid) = chrome::profile_owner(&dir) {
                open.insert(dir.clone(), lock);
                watch(dir, None);
                return Ok((pid, false));
            }
            ensure!(
                start.elapsed() < Duration::from_secs(20),
                "Chrome did not open the profile {name}; check that someone is logged in at the Mac"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    #[cfg(target_os = "linux")]
    {
    let mut child = chrome::desktop_command(&executable, &dir, extensions, display)
        .spawn()
        .with_context(|| format!("Cannot start {}", executable.display()))?;
    let pid = child.id();
    std::thread::sleep(Duration::from_millis(300));
    if let Some(status) = child.try_wait()? {
        bail!("Chrome exited during startup ({status}); check the display {display}");
    }
    open.insert(dir.clone(), lock);
    watch(dir, Some(child));
    Ok((pid, false))
    }
}

/// Frees the profile for others once its Chrome has ended.
fn watch(dir: PathBuf, child: Option<std::process::Child>) {
    std::thread::spawn(move || {
        if let Some(mut child) = child {
            let _ = child.wait();
        }
        while chrome::profile_owner(&dir).is_some() {
            std::thread::sleep(Duration::from_millis(500));
        }
        if let Some(open) = OPEN.lock().unwrap().as_mut() {
            open.remove(&dir);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_setting_is_optional_and_typed() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(configured_profile(root.path()).unwrap(), None);
        let file =
            crate::data_layout::DataLayout::from_root(root.path()).config_file("settings.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"computerUse":{"browser":{"profile":"work"}}}"#).unwrap();
        assert_eq!(
            configured_profile(root.path()).unwrap().as_deref(),
            Some("work")
        );
        std::fs::write(&file, r#"{"computerUse":{"browser":{"profile":1}}}"#).unwrap();
        assert!(configured_profile(root.path()).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn refuses_bad_names_and_profiles_of_other_sessions() {
        let root = tempfile::tempdir().unwrap();
        for bad in ["temporary", "../x", "a b", ""] {
            assert!(open(root.path(), bad, ":999").is_err(), "{bad}");
        }
        // This process has the profile open, but it is not a CUA Chrome.
        let dir = root.path().join("work");
        std::fs::create_dir(&dir).unwrap();
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
        std::os::unix::fs::symlink(
            format!("{}-{}", host.trim(), std::process::id()),
            dir.join("SingletonLock"),
        )
        .unwrap();
        let err = open(root.path(), "work", ":999").unwrap_err().to_string();
        assert!(err.contains("PROFILE_BUSY"), "{err}");
    }
}
