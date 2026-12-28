//! `!command` at the prompt: run a shell command yourself, as in the reference
//! CLI. The command and its output join the conversation so the model sees
//! them on the next turn; no approval is asked because the user typed it.
use crate::session::Session;
use anyhow::{Context, Result};
use deepseek_code_core::tools::background_shell;
use std::io::{IsTerminal, Read, Write};
use std::path::Path;
use std::time::Duration;

/// Characters of each stream kept in the conversation.
const MAX_STREAM: usize = 30_000;

fn clip(text: &str) -> String {
    let trimmed = text.trim_end();
    match trimmed.char_indices().nth(MAX_STREAM) {
        Some((end, _)) => format!("{}\n[output truncated]", &trimmed[..end]),
        None => trimmed.to_owned(),
    }
}

/// The transcript entry, in the reference CLI's format.
pub fn transcript(command: &str, stdout: &str, stderr: &str) -> String {
    format!(
        "<bash-input>{command}</bash-input>\n<bash-stdout>{}</bash-stdout><bash-stderr>{}</bash-stderr>",
        clip(stdout),
        clip(stderr)
    )
}

/// How often a running command's output is shown.
const POLL: Duration = Duration::from_millis(50);
/// Unfinished lines, such as a question or a progress dot, appear after this pause.
const PARTIAL_AFTER: u32 = 6;
/// A command the user typed runs until it ends or the user stops it.
const NO_LIMIT: Duration = Duration::from_secs(7 * 24 * 3600);
const RUNNING: &str = "     Running\u{2026} Ctrl+C to stop";

/// One output stream, read from the file the command writes it to.
struct Stream {
    file: std::fs::File,
    pending: Vec<u8>,
    quiet: u32,
}

impl Stream {
    fn open(path: &Path) -> Result<Self> {
        std::fs::OpenOptions::new().append(true).create(true).open(path)?;
        Ok(Self { file: std::fs::File::open(path)?, pending: Vec::new(), quiet: 0 })
    }

    /// New text that is ready to show: whole lines at once, the rest when the
    /// stream pauses or has ended.
    fn next(&mut self, ended: bool) -> Result<String> {
        let before = self.pending.len();
        self.file.read_to_end(&mut self.pending)?;
        self.quiet = if self.pending.len() > before { 0 } else { self.quiet + 1 };
        let mut end = self.pending.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
        if ended {
            end = self.pending.len();
        } else if end == 0 && self.quiet >= PARTIAL_AFTER {
            // Keep back a character whose last bytes have not arrived yet.
            end = match std::str::from_utf8(&self.pending) {
                Err(error) if error.error_len().is_none() => error.valid_up_to(),
                _ => self.pending.len(),
            };
        }
        let bytes: Vec<u8> = self.pending.drain(..end).collect();
        Ok(crate::terminal::tool_view::plain_terminal_text(&String::from_utf8_lossy(&bytes)))
    }
}

/// Shows output under the command while it runs and collects the logged rows.
struct View<W: Write> {
    out: W,
    color: bool,
    /// Draw the transient "Running…" row; only a terminal can erase it.
    live: bool,
    running: bool,
    row: String,
    shown: usize,
    rows: Vec<String>,
}

impl<W: Write> View<W> {
    fn new(out: W, color: bool, live: bool) -> Self {
        Self { out, color, live, running: false, row: String::new(), shown: 0, rows: Vec::new() }
    }

    fn style(&self, text: &str) -> String {
        if self.color { format!("\x1b[90m{text}\x1b[39m") } else { text.to_owned() }
    }

    fn hide_running(&mut self) -> Result<()> {
        if std::mem::take(&mut self.running) {
            write!(self.out, "\r\x1b[K")?;
        }
        Ok(())
    }

    fn show_running(&mut self) -> Result<()> {
        if self.live && !self.running && self.row.is_empty() {
            self.running = true;
            let text = self.style(RUNNING);
            write!(self.out, "{text}")?;
            self.out.flush()?;
        }
        Ok(())
    }

    fn push(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.hide_running()?;
        for part in text.split_inclusive('\n') {
            if self.row.is_empty() {
                self.row = if self.rows.is_empty() { "  \u{23bf}  " } else { "     " }.to_owned();
            }
            self.row.push_str(part.trim_end_matches(['\n', '\r']));
            let fresh = self.style(&self.row[self.shown..]);
            write!(self.out, "{fresh}")?;
            self.shown = self.row.len();
            if part.ends_with('\n') {
                self.end_row()?;
            }
        }
        self.out.flush()?;
        Ok(())
    }

    fn end_row(&mut self) -> Result<()> {
        if !self.row.is_empty() {
            writeln!(self.out)?;
            let row = std::mem::take(&mut self.row);
            self.rows.push(self.style(&row));
            self.shown = 0;
        }
        Ok(())
    }

    /// A line of its own, such as the exit code.
    fn note(&mut self, text: &str) -> Result<()> {
        self.hide_running()?;
        self.end_row()?;
        self.push(&format!("{text}\n"))
    }
}

fn saved(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    // Every kept character takes at most four bytes; leave room for escapes.
    std::fs::File::open(path)?.take(MAX_STREAM as u64 * 16).read_to_end(&mut bytes)?;
    Ok(crate::terminal::tool_view::plain_terminal_text(&String::from_utf8_lossy(&bytes)))
}

enum Ended {
    Exit(Option<i32>),
    Failed(anyhow::Error),
    Interrupted,
}

pub async fn run(session: &Session, command: &str) -> Result<()> {
    let command = command.trim();
    anyhow::ensure!(!command.is_empty(), "Type a command after !, e.g. !git status");
    let settings = deepseek_code_core::services::shell_settings::load(&session.paths.data_dir)?;
    let shell = settings.resolve(None, true)?;
    let directory = tempfile::tempdir().context("Cannot store command output")?;
    let logs = [directory.path().join("stdout"), directory.path().join("stderr")];
    let mut streams = [Stream::open(&logs[0])?, Stream::open(&logs[1])?];

    let color = std::env::var_os("NO_COLOR").is_none();
    crate::terminal::release_handoff();
    let mut history = crate::terminal::scrollback::Scrollback::take();
    let header = format!("! {}", crate::terminal::tool_view::plain_terminal_text(command));
    for line in header.lines() {
        let styled = if color {
            format!("\x1b[38;2;253;93;177m{line}\x1b[39m")
        } else {
            line.to_owned()
        };
        eprintln!("{styled}");
        history.push(styled, None);
    }

    let brush = shell.name == "brush";
    let work = async {
        let append = |path: &Path| std::fs::OpenOptions::new().append(true).open(path);
        let remote = deepseek_code_core::remote_project::user_command(
            &session.workspace,
            &session.id,
            command,
            [append(&logs[0])?, append(&logs[1])?],
        );
        if let Some(result) = remote.await {
            return result;
        }
        if brush {
            let out = deepseek_code_core::tools::brush_shell::execute_logged(
                command,
                &session.workspace,
                NO_LIMIT,
                None,
                Some((logs[0].clone(), logs[1].clone())),
            )
            .await?;
            return Ok(Some(out.exit_code));
        }
        let (mut child, _guard) = shell.command(command, &session.workspace).await?;
        background_shell::export_session_id(&mut child, shell.wsl.is_some());
        child
            .current_dir(&session.workspace)
            .stdin(std::process::Stdio::null())
            .stdout(append(&logs[0])?)
            .stderr(append(&logs[1])?)
            .kill_on_drop(true);
        let mut child = child.spawn().with_context(|| format!("Cannot start {}", shell.program))?;
        Ok(child.wait().await?.code())
    };
    let work = background_shell::scope(
        Some((session.paths.data_dir.clone(), session.id.clone())),
        work,
    );
    let mut view = View::new(std::io::stderr(), color, std::io::stderr().is_terminal());
    let ended = {
        tokio::pin!(work);
        let interrupted = crate::signals::interrupted();
        tokio::pin!(interrupted);
        let mut tick = tokio::time::interval(POLL);
        let started = std::time::Instant::now();
        loop {
            tokio::select! {
                result = &mut work => break match result {
                    Ok(code) => Ended::Exit(code),
                    Err(error) => Ended::Failed(error),
                },
                _ = &mut interrupted => break Ended::Interrupted,
                _ = tick.tick() => {
                    for stream in &mut streams {
                        view.push(&stream.next(false)?)?;
                    }
                    if started.elapsed() >= Duration::from_secs(1) {
                        view.show_running()?;
                    }
                }
            }
        }
    };
    if matches!(ended, Ended::Interrupted) {
        // The stopped command's last output is still on its way to the files.
        tokio::time::sleep(POLL * 2).await;
    }
    for stream in &mut streams {
        let rest = stream.next(true)?;
        view.push(&rest)?;
        view.end_row()?;
    }
    if brush {
        let limit = deepseek_code_core::tools::brush_shell::CAPTURE_LIMIT as u64;
        for log in &logs {
            if std::fs::metadata(log)?.len() >= limit {
                view.note("[output truncated]")?;
            }
        }
    }
    let mut stderr = saved(&logs[1])?;
    let mut status = |text: &str| {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        stderr.push_str(text);
    };
    match ended {
        // 141: a pipe's reader finished first, as in `seq 1000000 | head`.
        Ended::Exit(Some(0)) => {}
        Ended::Exit(Some(141)) if brush => {}
        Ended::Exit(code) => {
            let text = format!("Exit code {}", code.unwrap_or(-1));
            view.note(&text)?;
        }
        Ended::Failed(error) => {
            let text = format!("Error: {error:#}");
            view.note(&text)?;
            status(&text);
        }
        Ended::Interrupted => {
            view.note("Interrupted")?;
            status("[Interrupted by user]");
        }
    }
    if view.rows.is_empty() {
        view.note("(No output)")?;
    }
    view.hide_running()?;
    for row in view.rows {
        history.push(row, None);
    }
    history.save();
    session.store.append_prompt(
        &session.id,
        &transcript(command, &saved(&logs[0])?, &stderr),
        "shell_transcript",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires an interactive terminal and clipboard"]
    async fn shell_copy_terminal_fixture() {
        use clap::Parser;
        let dir = tempfile::tempdir().unwrap();
        let paths =
            deepseek_code_core::runtime::RuntimePaths::new(dir.path().join("data")).unwrap();
        let provider = serde_json::from_value(serde_json::json!({
            "id":"fixture", "name":"Fixture", "base_url":"http://127.0.0.1:1",
            "api_key":"fixture-only", "api_format":"openai", "enabled":true,
            "models":[{"id":"fixture", "name":"Fixture", "enabled":true,
                "supports_vision":false, "supports_web_search":false}]
        }))
        .unwrap();
        let selection = crate::config::Selection {
            providers: vec![provider],
            provider_id: "fixture".into(),
            model: "fixture".into(),
        };
        let cli = crate::args::Cli::parse_from(["dcl", "--print"]);
        let session = Session::open(&cli, &paths, selection, None).await.unwrap();
        run(&session, "echo COPY_OUTPUT_SENTINEL").await.unwrap();
        let mut editor = crate::terminal::input::editor::PromptEditor::default();
        editor.readline("❯ ").unwrap();
    }

    #[test]
    fn output_appears_while_the_command_still_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stdout");
        let mut stream = Stream::open(&path).unwrap();
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        let mut view = View::new(Vec::new(), false, true);
        view.show_running().unwrap();
        file.write_all("Open this URL:\nhttps://example.org/\nCode\u{ff1a}".as_bytes()).unwrap();
        file.write_all(&[0xe7, 0x99]).unwrap();
        view.push(&stream.next(false).unwrap()).unwrap();
        assert_eq!(view.rows, ["  \u{23bf}  Open this URL:", "     https://example.org/"]);
        let mut shown = String::new();
        for _ in 0..PARTIAL_AFTER {
            assert!(shown.is_empty());
            shown = stream.next(false).unwrap();
        }
        assert_eq!(shown, "Code\u{ff1a}", "a question without a newline, without half a character");
        view.push(&shown).unwrap();
        view.show_running().unwrap();
        file.write_all(&[0xbb, b'\n']).unwrap();
        view.push(&stream.next(true).unwrap()).unwrap();
        view.note("Exit code 1").unwrap();
        assert_eq!(view.rows[2..], ["     Code\u{ff1a}\u{767b}", "     Exit code 1"]);
        let screen = String::from_utf8(view.out).unwrap();
        assert_eq!(screen.matches("Running").count(), 1, "{screen:?}");
        assert!(screen.contains("stop\r\u{1b}[K  \u{23bf}  Open"), "{screen:?}");
    }

    #[test]
    fn transcript_matches_the_reference_format_and_is_bounded() {
        assert_eq!(
            transcript("git status", "clean\n", ""),
            "<bash-input>git status</bash-input>\n<bash-stdout>clean</bash-stdout><bash-stderr></bash-stderr>"
        );
        let long = "x".repeat(MAX_STREAM + 10);
        assert!(transcript("cat big", &long, "").contains("[output truncated]"));
    }
}
