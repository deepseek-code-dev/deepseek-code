//! The Bash and Monitor tool descriptions depend on the machine's default
//! shell: models otherwise mix shell syntaxes (for example PowerShell
//! arguments quoted bash-style).
//!
//! The description is part of the cached prompt prefix, so it is computed once
//! per process and rebuilt only after in-process shell settings change.

use super::background_shell;
use crate::services::shell_settings::{self, ResolvedShell, ShellSettings};
use std::sync::Mutex;

const BASH_DESCRIPTION: &str = "Run a command in a new process; exports do not persist. Foreground calls normally keep their directory; do not repeat a leading `cd`. Explicit background tasks default to the workspace root, not the foreground cwd. For nested projects, set `cwd` per call without changing the saved directory.

Use `command` with `&&` (stop on failure) or `;` (continue) for sequential steps. For independent work use `commands:[{command:'git status'},{command:'npm test',cwd:'ui',timeout:180000}]` instead. Up to 8 entries, checked individually, bounded parallel execution, ordered results with ok, exit_code and duration_ms. Only description, shell, timeout and force may accompany commands. Each entry starts in its own cwd or the same saved directory and cannot change the next call's directory. An entry's timeout (1–600000 ms) overrides the top-level timeout. Timeouts stop only that command; no background or interactive runs.

For local files use `Read`, `Grep`, and `Glob` in parallel; for chained file searches use `rg` if available, never recursive `grep`; fix all errors before re-running.

Background tasks and timed-out managed foreground commands wake you on completion. Never poll with foreground `sleep` loops or repeated TaskGet calls; continue other work or end your turn. Read the `<output-file>` in `<task-notification>`; a `<stderr-file>` there means stderr has content too. During managed background work a foreground `sleep` wait is refused. Unmanaged foreground timeouts stop the process tree.

After verifying a fix or retry, use `TaskUpdate` (`handledFailures` only) for resolved failure IDs from `<task-notification>`. Foreground errors need no acknowledgement.

When a call ends, every process it started is stopped, including background children and auto-spawned helper daemons. For services that must survive across calls, set `detach: true` (returns PID and log paths; stop explicitly). Use `run_in_background: true` only for finite tasks.

One call may edit files and test them: start with `set -e`, then use `sed -i`, `cat > FILE <<'EOF'`, a script or `apply_patch <<'EOF'`, then the check. Foreground results list files changed meanwhile, with diffs of small changes. `apply_patch`, `dc-write PATH --stdin` and `dc-edit PATH --old-string OLD --new-string NEW` use native file permissions instead of shell approval; read existing files first. They do not work in background or detached commands.

Foreground `dc-lsp definition FILE LINE CHARACTER`, `dc-lsp symbols FILE` and `dc-lsp search FILE QUERY` use the session LSP tool and print JSON for pipes. Positions start at 1. See `dc-lsp --help` for other operations and `--json` input.

Capture keeps up to 1 MiB per stream; long results show head and tail (100 KiB default). Permission checks apply outside the sandbox.";

/// The whole description where no program can be started; the commands follow.
const ALONE_DESCRIPTION: &str = "Run a Bash script in the built-in shell. No program can be started on this device: there is no Git, Python, Node, compiler or package manager, and `detach`, a PTY and another `shell` are refused. Exports do not persist; the directory does, so do not repeat a leading `cd`.

Pipes, redirections, here-documents, loops, functions, `$(...)`, `&&`, arrays and arithmetic work as in Bash. Use `command` for sequential steps, or `commands:[{command:'...'},{command:'...'}]` for up to 8 independent ones. For local files prefer `Read`, `Grep`, `Glob` and `Edit`. `run_in_background: true` moves a long script to the background, and you are told when it ends; never poll with `sleep`.

Foreground results list files changed meanwhile, with diffs of small changes. `apply_patch`, `dc-write PATH --stdin` and `dc-edit PATH --old-string OLD --new-string NEW` change files too. Status 141 means that a pipeline reader closed early.

Besides Bash builtins there are only these commands, each with its common options; one that lacks an option says so: `rg`, `dc-glob`, `dc-read`, ";

const GIT_BASH_NOTE: &str = "The default is Git Bash. Use $NAME for variables, /dev/null for discarded output and slash-separated paths. Native Windows executables receive translated path arguments. Set MSYS_NO_PATHCONV=1 for a command that needs its arguments verbatim, or use cygpath -w to supply a Windows path explicitly.";
const BRUSH_NOTE: &str = "The default is brush (built-in Rust brush-core POSIX/Bash shell). Use $NAME for variables, /dev/null for discarded output and Windows drive paths like D:/... (not MSYS2 /d/...). Standard Bash builtins and the full cross-platform GNU-compatible coreutils + findutils suite (including ls, find, xargs, cat, cp, mv, rm, mkdir, touch, head, tail, wc, sort, uniq, tr, cut, tee, date, du, df, env, dirname, basename, realpath, mktemp, split, tac, nl, comm, paste, base64, sha256sum, md5sum, nproc, uname, whoami, sleep) are built in and take precedence over Windows built-ins (such as cmd date/sort/find), so run them directly without PowerShell/cmd fallbacks or spawning WSL/Git Bash. `rg` (built-in ripgrep), `dc-glob`, and `dc-read` are built in so you can chain file search and read directly with pipes and `&&` (honoring `.gitignore` with 1-based line numbers; pass `--help` for flags; e.g. `rg \"HeaderBar\" src -g \"*.vue\" | head -20 && dc-read src/App.vue --offset 1 --limit 60`; use the native `Read` tool for images). `dc-todo-read` and `dc-todo-write` read and replace the session todo list, the same list as `TodoRead`/`TodoWrite`: `dc-todo-write` replaces the whole list with items in flag order (`--completed <text>`, `--in-progress <text>`, `--pending <text>`, or `--json '<todos>'`/`--stdin`/`--clear`) and prints it, so a step can be marked done right after the command that verifies it (e.g. `cargo test && dc-todo-write --completed \"Add tests\" --in-progress \"Update docs\"`). `dc-repos TEXT` lists this machine's Git repositories by name, path or clone URL. `dc-vault` is a builtin too: run it directly by name (e.g. `dc-vault list NAME --json`). `which` cannot find it, and `dcl vault` or a path to it starts another process that does not share this session's unlocked Vault. Active MCP tools (`mcp__<server>__<tool>`) are also registered without the `mcp__` prefix as `<server>__<tool>` commands so you can chain multiple MCP calls with `&&`, loops, variables, and pipes (pass schema-typed `--key value` flags, `--json '{...}'`, `--stdin`, or `--help`; e.g. `mobile-mcp__mobile_list_available_devices && mobile-mcp__mobile_click_on_screen_at_coordinates --device <id> --ref @e5 && sleep 1 && mobile-mcp__mobile_take_screenshot --device <id>`). Image blocks returned by MCP commands inside brush are both saved to a temp path and automatically attached (up to the newest 2) to the Bash tool result for visual inspection, so you can chain action + wait + screenshot in a single Bash call; prefer element `--ref` from `list_elements` over guessing pixel coordinates.";
const HOST_COMMANDS_NOTE: &str = " These commands are also available: `rg`, `dc-glob` and `dc-read` search and read files; `dc-todo-read` and `dc-todo-write` read and replace the session todo list (e.g. `cargo test && dc-todo-write --completed \"Add tests\" --in-progress \"Update docs\"`); `dc-repos TEXT` lists this machine's Git repositories by name, path or clone URL; `dc-vault` uses Vault entries, with `vault://NAME/FIELD` references resolved only in `dc-vault run -- PROGRAM ARGS...`; and active MCP tools (`mcp__<server>__<tool>`) run as `<server>__<tool>` with `--key value` flags, `--json '{...}'` or `--stdin`, except in detached and PTY commands. Pass `--help` for flags.";
const POWER_SHELL_NOTE: &str = "The default is Windows PowerShell 5.1 with UTF-8 I/O. Read environment values with $env:NAME and discard output with Out-Null. Use a newline between statements and test $? for conditional execution. Backticks escape special characters.";
const PWSH_NOTE: &str = "The default is PowerShell 7 with UTF-8 I/O. Use $env:NAME for the environment, Out-Null to discard output and a backtick for escaping. Conditional chains accept && and ||.";
const CMD_NOTE: &str = "The default is cmd.exe. Expand variables with %NAME%, redirect to NUL to discard output and quote paths containing spaces with double quotes.";
const FISH_NOTE: &str =
    "The default is fish. Use fish syntax, including set -x to export a variable.";
const WSL_NOTE_PREFIX: &str = "The default is WSL";
const WSL_NOTE_BODY: &str = ". Work with Linux paths inside the distribution. Drive C is normally mounted at /mnt/c, and launching Windows executables requires WSL interop.";
const OTHER_SHELL_HINT: &str =
    "To run a script for another interpreter listed in the `shell` parameter, pass `shell` directly instead of wrapping it inside the default shell, and write the command in that interpreter's syntax.";

/// Shell-aware text for the Bash and Monitor tools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BashTool {
    description: String,
    monitor_suffix: String,
    shell_parameter: String,
}

impl BashTool {
    pub(super) fn description(&self) -> &str {
        &self.description
    }

    pub(super) fn monitor_suffix(&self) -> &str {
        &self.monitor_suffix
    }

    pub(super) fn shell_parameter(&self) -> &str {
        &self.shell_parameter
    }
}

static CACHE: Mutex<Option<(u64, BashTool)>> = Mutex::new(None);

/// The shell-aware description for this machine, computed once per process and
/// shell-settings change. It must not vary between requests of a session.
pub(super) fn bash_tool() -> BashTool {
    let generation = shell_settings::generation();
    let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some((cached, tool)) = cache.as_ref() {
        if *cached == generation {
            return tool.clone();
        }
    }
    if crate::subprocess::off() {
        let tool = alone();
        *cache = Some((generation, tool.clone()));
        return tool;
    }
    let settings = background_shell::shell_settings().unwrap_or_default();
    let resolved = settings.resolve(None, false).ok();
    let tool = build(
        &settings,
        resolved.as_ref(),
        std::env::consts::OS,
        &|name| super::find_shell(name).is_some(),
    );
    *cache = Some((generation, tool.clone()));
    tool
}

fn alone() -> BashTool {
    let mut names: Vec<_> = super::shell_commands::alone().collect();
    names.sort_unstable();
    #[allow(unused_mut)]
    let mut description = format!("{ALONE_DESCRIPTION}`{}`.", names.join("`, `"));
    #[cfg(unix)]
    if super::host_commands::names().is_some() {
        description = description.replacen(
            "there is no Git, Python, Node, compiler or package manager, and",
            "only the commands named below run, all inside this app;",
            1,
        );
    }
    #[cfg(unix)]
    for command in super::host_commands::all() {
        description.push_str(&format!("\n\n`{}`: {}", command.name, command.about));
    }
    BashTool {
        description,
        monitor_suffix: String::new(),
        shell_parameter: "Only brush, the built-in shell.".into(),
    }
}

fn build(
    settings: &ShellSettings,
    default: Option<&ResolvedShell>,
    host_os: &str,
    found: &dyn Fn(&str) -> bool,
) -> BashTool {
    let mut shells = Vec::new();
    for name in [
        "bash",
        "brush",
        "zsh",
        "fish",
        "sh",
        "cmd",
        "powershell",
        "pwsh",
        "wsl",
    ] {
        let usable = match name {
            "bash" | "brush" => true,
            "cmd" | "powershell" => host_os == "windows",
            "wsl" => host_os == "windows" && settings.wsl.distribution.is_some(),
            _ => found(name),
        };
        if usable {
            shells.push(name);
        }
    }
    let available = default
        .map(|shell| shell.name.as_str())
        .filter(|name| shells.contains(name))
        .unwrap_or("bash");
    let is_git_bash_default =
        default.is_some_and(|shell| shell.name == "bash" && is_git_bash(&shell.program));

    let mut description = BASH_DESCRIPTION.to_owned();
    let mut monitor_suffix = String::new();
    if let Some(shell) = default {
        description.push_str("\n\n");
        if let Some(syntax) = shell_note(shell) {
            monitor_suffix = format!("\n\n{syntax}");
            description.push_str(&syntax);
        } else {
            description.push_str(&format!("The default is {}.", shell.name));
        }
        if shell.name == "brush" {
            description.push_str(" `sudo` cannot run Brush builtins; it searches its own PATH. Run `rg` directly, without sudo.");
            description.push_str(" In Brush `git grep`, `grep` and `rg`, use `vault-literal://NAME/FIELD` to search for the literal `vault://NAME/FIELD` without accessing the Vault. Do not mix search literals and credential references.");
        } else if shell.wsl.is_none() {
            description.push_str(HOST_COMMANDS_NOTE);
        }
        append_execution_note(&mut description, shell, host_os);
    }
    let default_family = syntax_family(available, available, false);
    if shells
        .iter()
        .any(|name| syntax_family(name, available, is_git_bash_default) != default_family)
    {
        for text in [&mut description, &mut monitor_suffix] {
            text.push_str("\n\n");
            text.push_str(OTHER_SHELL_HINT);
        }
    }

    BashTool {
        description,
        monitor_suffix,
        shell_parameter: format!("Choose from {} (default {available}).", shells.join(", ")),
    }
}

/// Foreground directory tracking, pipeline status and PTY availability for this shell.
fn append_execution_note(note: &mut String, shell: &ResolvedShell, host_os: &str) {
    let name = shell.name.as_str();
    note.push_str(if name == "fish" {
        " Foreground commands start in the workspace."
    } else {
        " Without an explicit `cwd`, a foreground call starts in the previous foreground call's directory. It reports `cwd` on the first call, when the directory changes or resets, and once after resume or context compaction. `start_cwd` is the launch directory, not a persistent change. Other tools resolve relative paths against the primary working directory."
    });
    if super::pipeline_failure_flag(shell.command_flag, name, shell.wsl.is_some()) {
        note.push_str(" With pipefail enabled, a failing pipeline stage can surface even when the last stage succeeds.");
    }
    if matches!(name, "bash" | "brush" | "sh" | "zsh" | "wsl") {
        note.push_str(
            " Status 141 indicates partial output because a pipeline reader closed early.",
        );
    }
    note.push_str(match (host_os, name) {
        ("linux" | "windows", "brush") => " A background PTY runs in Bash instead, merges stdout and stderr and requires a run without a sandbox policy or process timeout.",
        ("windows", "cmd" | "wsl") => " PTY interaction is unavailable with this shell.",
        ("linux" | "windows", _) => " A background PTY merges stdout and stderr and requires a run without a sandbox policy or process timeout.",
        _ => " PTY interaction is unavailable on this host.",
    });
}

/// Shells whose syntax differs when chosen explicitly. POSIX shells share one
/// family, but WSL counts separately from Git Bash and Windows shells because
/// its paths and available tools differ.
fn syntax_family(shell: &str, default: &str, is_git_bash_default: bool) -> &'static str {
    match shell {
        "bash" | "brush" | "sh" | "zsh" => "posix",
        "wsl" => {
            if is_git_bash_default || matches!(default, "powershell" | "pwsh" | "cmd") {
                "wsl"
            } else {
                "posix"
            }
        }
        "powershell" | "pwsh" => "powershell",
        "cmd" => "cmd",
        "fish" => "fish",
        _ => "other",
    }
}

/// Syntax guidance shared with Monitor; ordinary POSIX shells need no extra syntax hint.
fn shell_note(shell: &ResolvedShell) -> Option<String> {
    if let Some(wsl) = &shell.wsl {
        let distribution = wsl
            .distribution
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty());
        return Some(match distribution {
            Some(distribution) => {
                format!("{WSL_NOTE_PREFIX} ({distribution}){WSL_NOTE_BODY}")
            }
            None => format!("{WSL_NOTE_PREFIX}{WSL_NOTE_BODY}"),
        });
    }
    match shell.name.as_str() {
        "bash" if is_git_bash(&shell.program) => Some(GIT_BASH_NOTE.into()),
        "brush" => Some(BRUSH_NOTE.into()),
        "powershell" => Some(POWER_SHELL_NOTE.into()),
        "pwsh" => Some(PWSH_NOTE.into()),
        "cmd" => Some(CMD_NOTE.into()),
        "fish" => Some(FISH_NOTE.into()),
        _ => None,
    }
}

/// Git for Windows keeps `bash.exe` under a `Git` install directory.
fn is_git_bash(program: &str) -> bool {
    let normalized = program.replace('\\', "/").to_ascii_lowercase();
    let file = normalized.rsplit('/').next().unwrap_or_default();
    matches!(file, "bash.exe" | "git-bash.exe")
        && normalized.split('/').any(|component| component == "git")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::shell_settings::WslSettings;

    fn resolved(name: &str, program: &str) -> ResolvedShell {
        ResolvedShell {
            name: name.into(),
            program: program.into(),
            command_flag: "-c",
            source: "detected",
            wsl: None,
        }
    }

    fn wsl(distribution: Option<&str>) -> ResolvedShell {
        ResolvedShell {
            name: "wsl".into(),
            program: "wsl.exe".into(),
            command_flag: "-c",
            source: "settings",
            wsl: Some(WslSettings {
                distribution: distribution.map(str::to_owned),
                bash_path: "/bin/bash".into(),
            }),
        }
    }

    fn settings(default: &str, distribution: Option<&str>) -> ShellSettings {
        ShellSettings {
            tool_default: default.into(),
            wsl: WslSettings {
                distribution: distribution.map(str::to_owned),
                bash_path: "/bin/bash".into(),
            },
            ..Default::default()
        }
    }

    #[test]
    fn note_for_each_default_shell() {
        assert_eq!(
            shell_note(&resolved("bash", r"C:\Program Files\Git\bin\bash.exe")),
            Some(GIT_BASH_NOTE.to_string())
        );
        assert_eq!(
            shell_note(&resolved("bash", r"D:\tools\Git\usr\bin\bash.exe")),
            Some(GIT_BASH_NOTE.to_string())
        );
        assert_eq!(shell_note(&resolved("bash", "/bin/bash")), None);
        assert_eq!(shell_note(&resolved("bash", "/usr/bin/bash")), None);
        assert_eq!(shell_note(&resolved("zsh", "/bin/zsh")), None);
        assert_eq!(shell_note(&resolved("sh", "/bin/sh")), None);
        assert_eq!(
            shell_note(&wsl(Some("Ubuntu"))),
            Some(format!("{WSL_NOTE_PREFIX} (Ubuntu){WSL_NOTE_BODY}"))
        );
        assert_eq!(
            shell_note(&wsl(None)),
            Some(format!("{WSL_NOTE_PREFIX}{WSL_NOTE_BODY}"))
        );
        assert_eq!(
            shell_note(&resolved("powershell", "powershell.exe")),
            Some(POWER_SHELL_NOTE.to_string())
        );
        assert_eq!(
            shell_note(&resolved("pwsh", "pwsh.exe")),
            Some(PWSH_NOTE.to_string())
        );
        assert_eq!(
            shell_note(&resolved("cmd", "cmd.exe")),
            Some(CMD_NOTE.to_string())
        );
        assert_eq!(
            shell_note(&resolved("fish", "fish")),
            Some(FISH_NOTE.to_string())
        );
    }

    #[test]
    fn git_bash_detection_needs_a_git_install_and_exe() {
        assert!(is_git_bash(r"C:\Program Files\Git\bin\bash.exe"));
        assert!(is_git_bash("C:/Program Files/Git/usr/bin/bash.exe"));
        assert!(is_git_bash(r"C:\Program Files\Git\git-bash.exe"));
        assert!(!is_git_bash("/bin/bash"));
        assert!(!is_git_bash("/home/git/bin/bash"));
        assert!(!is_git_bash(r"C:\msys64\usr\bin\bash.exe"));
    }

    #[test]
    fn linux_lists_only_detected_shells_and_keeps_bash() {
        let tool = build(
            &settings("bash", None),
            Some(&resolved("bash", "/bin/bash")),
            "linux",
            &|name| name == "bash",
        );
        assert_eq!(tool.shell_parameter(), "Choose from bash, brush (default bash).");
        assert_eq!(tool.monitor_suffix(), "");

        let tool = build(
            &settings("bash", None),
            Some(&resolved("bash", "/bin/bash")),
            "linux",
            &|name| matches!(name, "bash" | "zsh" | "fish" | "sh" | "pwsh"),
        );
        assert_eq!(
            tool.shell_parameter(),
            "Choose from bash, brush, zsh, fish, sh, pwsh (default bash)."
        );
        assert_eq!(tool.monitor_suffix(), format!("\n\n{OTHER_SHELL_HINT}"));
    }

    #[test]
    fn hint_only_appears_for_another_syntax_family() {
        let posix_only = build(
            &settings("bash", None),
            Some(&resolved("bash", "/bin/bash")),
            "linux",
            &|name| matches!(name, "bash" | "sh" | "zsh"),
        );
        assert_eq!(
            posix_only.shell_parameter(),
            "Choose from bash, brush, zsh, sh (default bash)."
        );
        assert_eq!(posix_only.monitor_suffix(), "");
        assert!(!posix_only.description().contains(OTHER_SHELL_HINT));

        let with_pwsh = build(
            &settings("bash", None),
            Some(&resolved("bash", "/bin/bash")),
            "linux",
            &|name| matches!(name, "bash" | "sh" | "pwsh"),
        );
        assert_eq!(
            with_pwsh.shell_parameter(),
            "Choose from bash, brush, sh, pwsh (default bash)."
        );
        assert_eq!(
            with_pwsh.monitor_suffix(),
            format!("\n\n{OTHER_SHELL_HINT}")
        );

        let git_bash = build(
            &settings("bash", None),
            Some(&resolved("bash", r"C:\Program Files\Git\bin\bash.exe")),
            "windows",
            &|name| matches!(name, "bash" | "sh" | "zsh"),
        );
        assert_eq!(
            git_bash.shell_parameter(),
            "Choose from bash, brush, zsh, sh, cmd, powershell (default bash)."
        );
        assert_eq!(
            git_bash.monitor_suffix(),
            format!("\n\n{GIT_BASH_NOTE}\n\n{OTHER_SHELL_HINT}")
        );

        let powershell_default = build(
            &settings("powershell", None),
            Some(&resolved("powershell", "powershell.exe")),
            "windows",
            &|name| name == "bash",
        );
        assert_eq!(
            powershell_default.shell_parameter(),
            "Choose from bash, brush, cmd, powershell (default powershell)."
        );
        assert_eq!(
            powershell_default.monitor_suffix(),
            format!("\n\n{POWER_SHELL_NOTE}\n\n{OTHER_SHELL_HINT}")
        );
    }

    #[test]
    fn wsl_counts_as_a_separate_family_from_git_bash_and_windows_shells() {
        let git_bash_with_wsl = build(
            &settings("bash", Some("Ubuntu")),
            Some(&resolved("bash", r"C:\Program Files\Git\bin\bash.exe")),
            "windows",
            &|_| false,
        );
        assert_eq!(
            git_bash_with_wsl.shell_parameter(),
            "Choose from bash, brush, cmd, powershell, wsl (default bash)."
        );
        assert!(git_bash_with_wsl
            .monitor_suffix()
            .ends_with(OTHER_SHELL_HINT));

        assert_eq!(syntax_family("wsl", "bash", true), "wsl");
        assert_eq!(syntax_family("wsl", "bash", false), "posix");
        assert_eq!(syntax_family("wsl", "wsl", false), "posix");
        assert_eq!(syntax_family("wsl", "powershell", false), "wsl");
    }

    #[test]
    fn non_windows_never_offers_cmd_powershell_or_wsl() {
        let tool = build(&settings("cmd", Some("Ubuntu")), None, "linux", &|name| {
            matches!(
                name,
                "bash" | "zsh" | "fish" | "sh" | "cmd" | "powershell" | "pwsh" | "wsl"
            )
        });
        assert_eq!(
            tool.shell_parameter(),
            "Choose from bash, brush, zsh, fish, sh, pwsh (default bash)."
        );
        assert!(!tool.shell_parameter().contains("cmd"));
        assert!(!tool.shell_parameter().contains("powershell"));
        assert!(!tool.shell_parameter().contains("wsl"));
    }

    #[test]
    fn windows_lists_builtin_shells_and_configured_wsl() {
        let tool = build(
            &settings("powershell", Some("Ubuntu")),
            Some(&resolved(
                "powershell",
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            )),
            "windows",
            &|name| name == "pwsh",
        );
        assert_eq!(
            tool.shell_parameter(),
            "Choose from bash, brush, cmd, powershell, pwsh, wsl (default powershell)."
        );
        assert!(tool
            .monitor_suffix()
            .starts_with(&format!("\n\n{POWER_SHELL_NOTE}")));
        assert!(tool.monitor_suffix().ends_with(OTHER_SHELL_HINT));

        let tool = build(
            &settings("bash", None),
            Some(&resolved("bash", r"C:\Program Files\Git\bin\bash.exe")),
            "windows",
            &|name| matches!(name, "bash" | "zsh" | "fish" | "sh"),
        );
        assert_eq!(
            tool.shell_parameter(),
            "Choose from bash, brush, zsh, fish, sh, cmd, powershell (default bash)."
        );
        assert_eq!(
            tool.monitor_suffix(),
            format!("\n\n{GIT_BASH_NOTE}\n\n{OTHER_SHELL_HINT}")
        );
    }

    #[test]
    fn default_other_than_bash_states_the_actual_default() {
        let tool = build(
            &settings("zsh", None),
            Some(&resolved("zsh", "/bin/zsh")),
            "linux",
            &|name| matches!(name, "bash" | "zsh"),
        );
        assert_eq!(
            tool.shell_parameter(),
            "Choose from bash, brush, zsh (default zsh)."
        );
        assert_eq!(tool.monitor_suffix(), "");
    }

    #[test]
    fn description_matches_the_resolved_shell_and_host() {
        assert!(
            BASH_DESCRIPTION.chars().count() <= 2700,
            "BASH_DESCRIPTION length: {}",
            BASH_DESCRIPTION.chars().count()
        );
        for (label, host, shell) in [
            (
                "Git Bash",
                "windows",
                resolved("bash", r"C:\Program Files\Git\bin\bash.exe"),
            ),
            (
                "PowerShell 5.1",
                "windows",
                resolved("powershell", "powershell.exe"),
            ),
            ("PowerShell 7", "windows", resolved("pwsh", "pwsh.exe")),
            ("cmd", "windows", resolved("cmd", "cmd.exe")),
            ("bash on Linux", "linux", resolved("bash", "/bin/bash")),
            ("zsh on macOS", "macos", resolved("zsh", "/bin/zsh")),
            ("fish", "linux", resolved("fish", "/usr/bin/fish")),
            ("WSL", "windows", wsl(Some("Ubuntu"))),
            ("sh", "linux", resolved("sh", "/bin/sh")),
        ] {
            let name = shell.name.as_str();
            let tool = build(&settings(name, Some("Ubuntu")), Some(&shell), host, &|n| {
                matches!(n, "sh" | "pwsh") || n == name
            });
            let text = tool.description();
            let lower = text.to_ascii_lowercase();
            let words: Vec<_> = lower.split(|c: char| !c.is_ascii_alphanumeric()).collect();
            let interpreter = if name == "pwsh" { "powershell" } else { name };
            for other in [
                "bash",
                "powershell",
                "pwsh",
                "cmd",
                "sh",
                "zsh",
                "fish",
                "wsl",
            ] {
                assert_eq!(
                    words.contains(&other),
                    interpreter == other,
                    "{label}: {other}"
                );
            }
            assert_eq!(text.contains("Git Bash"), label == "Git Bash");
            assert_eq!(text.contains("PowerShell 5.1"), name == "powershell");
            assert_eq!(text.contains("PowerShell 7"), name == "pwsh");
            assert_eq!(
                text.contains("when the directory changes or resets, and once after resume or context compaction"),
                name != "fish"
            );
            assert_eq!(
                text.contains("Foreground commands start in the workspace"),
                name == "fish"
            );
            assert_eq!(text.contains("pipefail"), matches!(name, "bash" | "zsh"));
            assert_eq!(
                text.contains("141"),
                matches!(name, "bash" | "zsh" | "sh" | "wsl")
            );
            let supports_pty = host != "macos" && !matches!(name, "cmd" | "wsl");
            assert_eq!(text.contains("PTY merges stdout and stderr"), supports_pty);
            assert_eq!(
                text.contains("PTY interaction is unavailable"),
                !supports_pty
            );
            assert!(text.ends_with(OTHER_SHELL_HINT));
            println!(
                "{}",
                serde_json::json!({
                    "shell_fixture": label, "description": text, "shell_parameter": tool.shell_parameter()
                })
            );
        }
    }

    #[test]
    fn description_says_calls_stop_their_processes_and_detach_survives() {
        for (label, host, shell) in [
            (
                "Git Bash",
                "windows",
                resolved("bash", r"C:\Program Files\Git\bin\bash.exe"),
            ),
            ("bash on Linux", "linux", resolved("bash", "/bin/bash")),
        ] {
            let tool = build(&settings("bash", None), Some(&shell), host, &|n| {
                n == "bash"
            });
            let text = tool.description();
            assert!(
                text.contains("every process it started is stopped"),
                "{label}: {text}"
            );
            assert!(
                text.contains("auto-spawned helper daemons"),
                "{label}: {text}"
            );
            assert!(text.contains("`detach: true`"), "{label}: {text}");
            assert!(
                text.contains("must survive across calls"),
                "{label}: {text}"
            );
            assert!(
                text.contains("Use `run_in_background: true` only for finite tasks"),
                "{label}: {text}"
            );
        }
    }

    #[test]
    fn cached_description_is_stable_for_the_process() {
        assert_eq!(bash_tool(), bash_tool());
        assert!(!bash_tool().shell_parameter().is_empty());
    }

    #[test]
    fn brush_describes_literal_searches_and_the_sudo_boundary() {
        let brush = resolved("brush", "brush");
        let tool = build(&settings("brush", None), Some(&brush), "linux", &|_| true);
        assert!(tool.description().contains("vault-literal://NAME/FIELD"));
        assert!(tool
            .description()
            .contains("`sudo` cannot run Brush builtins"));
        assert!(tool
            .description()
            .contains("Foreground errors need no acknowledgement"));
    }

    #[test]
    fn bash_description_reinforces_efficiency_rules() {
        assert!(BASH_DESCRIPTION.contains("do not repeat a leading `cd`"));
        assert!(BASH_DESCRIPTION.contains("not the foreground cwd"));
        assert!(BASH_DESCRIPTION.contains("exports do not persist"));
        assert!(BASH_DESCRIPTION.contains("For local files use `Read`, `Grep`, and `Glob`"));
        assert!(BASH_DESCRIPTION.contains("chained file searches use `rg` if available"));
        assert!(BASH_DESCRIPTION.contains("never recursive `grep`"));
        assert!(!BASH_DESCRIPTION.contains("--exclude-dir"));
        assert!(BASH_DESCRIPTION.contains("Use `command` with `&&` (stop on failure)"));
        assert!(BASH_DESCRIPTION.contains("fix all errors before re-running"));
        assert!(BASH_DESCRIPTION.contains("Never poll with foreground `sleep` loops"));
        assert!(BASH_DESCRIPTION.contains("foreground `sleep` wait is refused"));
    }
}
