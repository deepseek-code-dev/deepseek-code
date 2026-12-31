//! Desktop has no console on Windows: a console program started without
//! `CREATE_NO_WINDOW` opens a black window. This reads the sources, because the
//! windows themselves can only be seen on Windows.
use std::path::{Path, PathBuf};

/// Programs that exist on Unix only, windows meant to be seen, and commands
/// that get their flags where they are spawned.
const EXEMPT: &[(&str, &str)] = &[
    ("Command::new(\"kill\")", ""),
    ("Command::new(\"sh\")", ""),
    ("Command::new(\"/", ""),
    ("Command::new(\"open\")", ""),
    ("Command::new(\"xdg-open\")", ""),
    ("Command::new(\"osascript\")", ""),
    ("Command::new(\"notify-send\")", ""),
    ("Command::new(\"pbcopy\")", ""),
    ("Command::new(\"pbpaste\")", ""),
    ("Command::new(\"x-terminal-emulator\")", ""),
    ("Command::new(\"explorer\")", ""),
    ("Command::new(\"which\")", ""),
    // The user's Chrome for Computer Use; built on Linux only.
    ("Command::new(executable)", "tools/cua_repl/browser.rs"),
    // Starts this test binary again.
    (
        "Command::new(std::env::current_exe().unwrap())",
        "routes/providers.rs",
    ),
    ("Command::new(\"wait\")", "process/mod.rs"),
    // Pseudo-terminals, sandboxes and the remote agent: no window, or not Windows.
    ("", "tools/conpty.rs"),
    ("", "tools/pty_"),
    ("", "tools/linux_env.rs"),
    ("", "tools/sandbox.rs"),
    ("", "remote_project/agent.rs"),
    ("", "local_coordination/workspace.rs"),
    // Flags are set by the function that starts the prepared command.
    (
        "Command::new(crate::executable::private",
        "services/session_worker.rs",
    ),
    (
        "Command::new(crate::executable::private",
        "services/background_sessions.rs",
    ),
    (
        "Command::new(crate::executable::private",
        "services/batch.rs",
    ),
    (
        "Command::new(crate::executable::private",
        "script_workflow.rs",
    ),
    ("Command::new(\"git\")", "project_knowledge/git.rs"),
    ("Command::new(&self.config.command)", "mcp/mod.rs"),
    ("", "tools/ssh/dev.rs"),
];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            if !path.ends_with("tests") {
                sources(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs")
            && !path.to_string_lossy().ends_with("tests.rs")
        {
            out.push(path);
        }
    }
}

#[test]
fn background_programs_open_no_window_on_windows() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for dir in ["crates/runtime/src", "crates/server/src", "src-tauri/src"] {
        sources(&root.join(dir), &mut files);
    }
    assert!(files.len() > 300, "sources not found");
    let mut missing = Vec::new();
    for file in files {
        let name = file.to_string_lossy().replace('\\', "/");
        let text = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            // Test modules close a file here.
            if line.starts_with("mod tests") || line.starts_with("mod test ") {
                break;
            }
            if !line.contains("Command::new(") || line.trim_start().starts_with("//") {
                continue;
            }
            let exempt = EXEMPT
                .iter()
                .any(|(call, path)| line.contains(call) && name.contains(path));
            // The flag is set in the statements that prepare the command.
            let near = &lines[index..lines.len().min(index + 120)];
            let hidden = near
                .iter()
                .any(|l| l.contains("hide_window()") || l.contains("creation_flags("));
            if !exempt && !hidden {
                missing.push(format!("{name}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "add .hide_window() (hidden_window.rs) or an exemption:\n{}",
        missing.join("\n")
    );
}
