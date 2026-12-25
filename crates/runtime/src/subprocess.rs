//! The "no subprocess" switch: the engine works without starting programs.
//!
//! iOS does not let an app start a process, so the switch is always on there.
//! Elsewhere `no_subprocess` in the user's settings or the environment turns it
//! on, which is also how the behavior is tested on a computer. It is read once,
//! when the process starts.
//!
//! Tools that need a program are not offered to the model, local MCP servers do
//! not start, and every launch that is still reached fails with [`MESSAGE`].
//! Bash stays: its built-in shell runs scripts and common commands in this
//! process.
//! dcl's own session worker is not covered: the terminal needs it, and iOS has
//! no dcl.
use std::path::Path;
use std::sync::OnceLock;

pub const KEY: &str = "no_subprocess";
const ENV: &str = "DEEPSEEK_CODE_NO_SUBPROCESS";
pub const MESSAGE: &str = "Starting programs is turned off (no_subprocess)";

static OFF: OnceLock<bool> = OnceLock::new();

/// Built-in tools that cannot work without starting a program.
const TOOLS: &[&str] = &[
    "PowerShell",
    "Monitor",
    "TaskInput",
    "Python",
    "Node",
    "Workflow",
    "PluginRun",
    "LSP",
    "GitHub",
    "SSH",
    "MySQL",
    "Postgres",
    "Browser",
    "OcrImage",
    "computer_control",
    "cua_js",
    "cua_js_reset",
    "worktree",
    "EnterWorktree",
    "ExitWorktree",
    "Restart",
];

fn flag(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

fn resolve(ios: bool, env: Option<&str>, saved: bool) -> bool {
    ios || env.and_then(flag).unwrap_or(saved)
}

fn environment() -> Option<String> {
    std::env::var(ENV).ok()
}

/// The saved setting, which applies to programs started from now on.
pub fn saved(data_dir: &Path) -> bool {
    crate::services::shell_settings::document(data_dir).is_ok_and(|doc| doc[KEY] == true)
}

pub fn set(data_dir: &Path, on: bool) -> anyhow::Result<()> {
    use crate::services::shell_settings::{document, save_document};
    let mut doc = document(data_dir)?;
    doc[KEY] = on.into();
    save_document(data_dir, &doc)
}

/// Reads the switch for this process. Later calls change nothing.
pub fn init(data_dir: &Path) {
    let ios = cfg!(target_os = "ios");
    OFF.get_or_init(|| resolve(ios, environment().as_deref(), saved(data_dir)));
}

/// Makes a write to a pipe or connection whose reader has gone fail instead of
/// ending the process. Rust's own `main` does this; the entry point of a mobile
/// app does not, and `while :; do echo; done | head` would close the app.
#[cfg(unix)]
pub fn ignore_broken_pipes() {
    // SAFETY: SIG_IGN installs no handler.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
}

/// Raises the number of files this process may have open to `wanted`, or to what
/// the system allows. An iOS app starts with 256, and a script's subshells alone
/// can take more. Programs would inherit it, so this is for a host that starts none.
#[cfg(unix)]
pub fn raise_open_files(wanted: u64) -> std::io::Result<u64> {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: `limit` outlives both calls.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let target = (wanted as libc::rlim_t).min(limit.rlim_max);
        if target > limit.rlim_cur {
            limit.rlim_cur = target;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(limit.rlim_cur as u64)
}

/// Whether this process must not start programs.
pub fn off() -> bool {
    match OFF.get() {
        Some(off) => *off,
        None => resolve(cfg!(target_os = "ios"), environment().as_deref(), false),
    }
}

pub fn check() -> std::io::Result<()> {
    if off() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            MESSAGE,
        ));
    }
    Ok(())
}

/// Whether the model may be offered this built-in tool.
pub fn offers(tool: &str) -> bool {
    !off() || !needs_program(tool)
}

fn needs_program(tool: &str) -> bool {
    // The recognizer of the operating system needs none.
    if tool == "OcrImage" && crate::ocr::in_process() {
        return false;
    }
    TOOLS.contains(&tool) || crate::tools::external_agents::is_external_agent(tool)
}

/// Why a call cannot run. The user's own tools are shell commands.
pub(crate) fn refusal(tool: &str, custom: impl FnOnce() -> bool) -> Option<String> {
    (off() && (needs_program(tool) || custom()))
        .then(|| format!("{tool} is not available. {MESSAGE}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_open_file_limit_only_goes_up() {
        let now = raise_open_files(0).unwrap();
        assert!(now > 0);
        assert_eq!(raise_open_files(now + 1).unwrap().max(now), raise_open_files(0).unwrap());
        assert!(raise_open_files(0).unwrap() >= now);
    }

    #[test]
    fn ios_wins_over_the_environment_and_that_over_the_setting() {
        assert!(!resolve(false, None, false));
        assert!(resolve(false, None, true));
        assert!(resolve(false, Some("1"), false));
        assert!(!resolve(false, Some("false"), true));
        assert!(resolve(false, Some("?"), true));
        assert!(resolve(true, Some("0"), false));
    }

    #[test]
    fn the_setting_keeps_other_settings() {
        let dir = tempfile::tempdir().unwrap();
        crate::services::shell_settings::set(dir.path(), "toolDefault", "bash").unwrap();
        assert!(!saved(dir.path()));
        set(dir.path(), true).unwrap();
        assert!(saved(dir.path()));
        let doc = crate::services::shell_settings::document(dir.path()).unwrap();
        assert_eq!(doc["shell"]["toolDefault"], "bash");
        set(dir.path(), false).unwrap();
        assert!(!saved(dir.path()));
    }

    /// Every name in the list is a real tool, so a renamed one is noticed.
    #[test]
    fn the_listed_tools_exist() {
        let mut known: Vec<_> = crate::tools::get_tool_definitions()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        // Offered only in some sessions or on some platforms.
        known.extend(["Workflow", "PowerShell", "Restart", "worktree"].map(String::from));
        let missing: Vec<_> = TOOLS
            .iter()
            .filter(|name| !known.iter().any(|tool| tool == *name))
            .collect();
        assert!(missing.is_empty(), "{missing:?}");
    }
}
