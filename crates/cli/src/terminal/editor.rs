//! Inline terminal editor. The normal screen preserves transcript scrollback;
//! clicks toggle tool results; dragging selects and copies visible text. No alternate screen is used; all modes are restored on exit.
#[path = "editor/completion.rs"]
mod completion;
#[path = "editor/details_panel.rs"]
mod details_panel;
#[path = "editor/key_loop.rs"]
mod key_loop;
#[path = "editor/observations.rs"]
mod observations;
#[path = "editor/overlay.rs"]
mod overlay;
#[path = "editor/screen.rs"]
mod screen;
use completion::*;
use details_panel::*;
use observations::*;
use overlay::*;
use screen::*;
pub(crate) use completion::{argument_matches, matches};
pub(crate) use details_panel::{DetailsPanel, DisplayLine, HitTarget, TextStyle};
pub(crate) use screen::Screen;

use crossterm::{
    cursor::{MoveDown, MoveTo, MoveToColumn, MoveUp},
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    },
    execute, queue,
    style::{Attribute, ResetColor, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType},
};
#[cfg(test)]
use crate::terminal::todos::pinned_rows;
pub(crate) use deepseek_code_tui::text::{clip_cells, clipped, wrap_detail};
use std::io::{self, Write};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub struct PromptEditor {
    notices: Option<std::sync::mpsc::Receiver<String>>,
    observations: Option<std::sync::mpsc::Receiver<super::ObservationMessage>>,
    observation_status: Option<crate::observe::ObservationStatus>,
    /// Ctrl+T in the observer applies only to this stretch of read-only input.
    observation_todos_collapsed: bool,
    /// One Markdown stream per observed assistant segment, in arrival order.
    observed_text: Vec<ObservedMarkdown>,
    history: Vec<String>,
    /// The last line sent at this prompt was a slash command.
    after_command: bool,
    pending_draft: String,
    pending_cursor: Option<usize>,
    pending_paste: crate::terminal::paste_input::Pastes,
    paste_warning: Option<String>,
    permission_mode: String,
    commands: Vec<(String, String)>,
    /// Saved provider IDs for `/provider refresh` completion.
    provider_ids: Vec<String>,
    details: DetailsPanel,
    /// The conversation for keyboard scrolling and Ctrl+O.
    transcript: Vec<crate::terminal::change_view::Line>,
    transcript_source: Option<crate::repl::TranscriptSource>,
    transcript_printed: bool,
    /// Suggested next prompts, generated after a turn; Tab accepts one.
    suggestions: Option<std::sync::mpsc::Receiver<Option<crate::prompt_suggestion::Ghost>>>,
    suggestion: Option<crate::prompt_suggestion::Ghost>,
    /// Project root for `@` file completion, and its files once listed.
    workspace: Option<std::path::PathBuf>,
    files: Option<Vec<String>>,
    /// Background shells still running, shown as "1 shell · ↓ to manage".
    shells: usize,
    /// Background monitors still running, shown next to the shells.
    monitors: usize,
    /// Scheduled cron jobs visible to this session, shown next to monitors.
    crons: usize,
    background_counter: Option<Box<dyn Fn() -> (usize, usize, usize) + Send>>,
    /// Rows for running background agents at a width, shown above the editor.
    subagent_context: Option<(deepseek_code_core::services::ServiceContext, String)>,
    agent_details: Option<Box<dyn Fn(&crate::background_commands::HistoryAddress) -> String + Send>>,
    /// Background count and rows for running agents, shown above the editor.
    agent_rows: Option<Box<dyn Fn() -> (usize, Vec<crate::background_commands::Agent>) + Send>>,
    /// The model and reasoning effort, at the right of the footer.
    effort: Option<String>,
    effort_control: Option<(
        std::sync::Arc<std::sync::Mutex<Option<String>>>,
        tokio::sync::mpsc::UnboundedSender<bool>,
    )>,
    status_bar: Option<
        std::sync::Arc<std::sync::Mutex<Option<crate::terminal::status_bar::StatusBarData>>>,
    >,
    /// The todo list that ctrl+t shows above the input.
    todos: Option<Box<dyn Fn() -> Vec<(String, String)> + Send>>,
    /// Vim-style editing (`/vim`).
    vim: bool,
    keybindings: crate::keybindings::Keybindings,
}
impl Default for PromptEditor {
    fn default() -> Self {
        Self {
            notices: None,
            observations: None,
            observation_status: None,
            observation_todos_collapsed: false,
            observed_text: Vec::new(),
            history: Vec::new(),
            after_command: false,
            pending_draft: String::new(),
            pending_cursor: None,
            pending_paste: Default::default(),
            paste_warning: None,
            permission_mode: "ask".into(),
            details: DetailsPanel::default(),
            transcript: Vec::new(),
            transcript_source: None,
            transcript_printed: false,
            suggestions: None,
            suggestion: None,
            workspace: None,
            files: None,
            shells: 0,
            monitors: 0,
            crons: 0,
            background_counter: None,
            agent_rows: None,
            agent_details: None,
            subagent_context: None,
            todos: None,
            effort: None,
            effort_control: None,
            status_bar: None,
            vim: false,
            keybindings: crate::keybindings::Keybindings::default(),
            commands: crate::command_catalog::COMMANDS
                .iter()
                .map(|(n, d)| (n.to_string(), d.to_string()))
                .collect(),
            provider_ids: Vec::new(),
        }
    }
}
struct RawMode {
    exiting: bool,
}
impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = execute!(
            crate::terminal_output::stderr(),
            DisableBracketedPaste,
            DisableMouseCapture,
            ResetColor
        );
        crate::terminal::screen_mode::restore_input(self.exiting);
    }
}
/// Moves the cursor between the rows of a multi-line prompt; false at the edges.
fn vertical_move(buffer: &mut Buffer, prompt: &str, down: bool) -> bool {
    let width = (crate::terminal::size().0 as usize)
        .saturating_sub(1)
        .max(4);
    let Some(cursor) = crate::terminal::prompt_display::vertical_cursor(
        prompt,
        &buffer.chars,
        buffer.cursor,
        width,
        down,
    ) else {
        return false;
    };
    buffer.cursor = cursor;
    true
}

#[derive(Default, Clone)]
struct Buffer {
    chars: Vec<char>,
    cursor: usize,
    pastes: crate::terminal::paste_input::Pastes,
}
impl Buffer {
    fn text(&self) -> String {
        self.chars.iter().collect()
    }
    fn set(&mut self, text: &str) {
        self.pastes = Default::default();
        self.chars = text.chars().collect();
        self.cursor = self.chars.len();
    }
    fn insert(&mut self, text: &str) {
        self.pastes.insert(&mut self.chars, &mut self.cursor, text);
    }
    fn paste(&mut self, text: &str) -> Option<String> {
        self.pastes.paste(&mut self.chars, &mut self.cursor, text)
    }
    fn delete(&mut self, range: std::ops::Range<usize>) {
        self.pastes.delete(range.clone());
        self.chars.drain(range);
    }
}

fn move_screen_row(out: &mut impl Write, current: &mut usize, target: usize) -> io::Result<()> {
    if target < *current {
        queue!(out, MoveUp((*current - target) as u16))?;
    } else if target > *current {
        queue!(out, MoveDown((target - *current) as u16))?;
    }
    *current = target;
    Ok(())
}

fn editor_mouse_event(kind: MouseEventKind) -> bool {
    matches!(
        kind,
        MouseEventKind::Down(MouseButton::Left)
            | MouseEventKind::Up(MouseButton::Left)
            | MouseEventKind::Drag(MouseButton::Left)
            // A right click on a retained drag selection copies it.
            | MouseEventKind::Down(MouseButton::Right)
            | MouseEventKind::Up(MouseButton::Right)
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
    )
}

fn read_editor_event(
    reader: &mut crate::terminal::paste_input::Reader,
) -> io::Result<Option<Event>> {
    read_editor_event_with_timeout(reader, std::time::Duration::from_millis(100))
}

fn read_editor_event_with_timeout(
    reader: &mut crate::terminal::paste_input::Reader,
    timeout: std::time::Duration,
) -> io::Result<Option<Event>> {
    loop {
        let Some(event) = reader.next(timeout)? else {
            return Ok(None);
        };
        if let Event::Mouse(mouse) = &event {
            if !editor_mouse_event(mouse.kind) {
                continue;
            }
        }
        return Ok(Some(event));
    }
}

/// The footer's background hint: running shells and monitors plus scheduled
/// cron jobs, such as "4 shells, 2 monitors, 1 cron · ↓ to manage"; nothing
/// when all counts are zero.
pub(crate) fn background_label(shells: usize, monitors: usize, crons: usize) -> Option<String> {
    let mut parts = Vec::new();
    if shells > 0 {
        parts.push(format!("{shells} shell{}", if shells == 1 { "" } else { "s" }));
    }
    if monitors > 0 {
        parts.push(format!("{monitors} monitor{}", if monitors == 1 { "" } else { "s" }));
    }
    if crons > 0 {
        parts.push(format!("{crons} cron{}", if crons == 1 { "" } else { "s" }));
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!("{} \u{b7} \u{2193} to manage", parts.join(", ")))
    }
}

/// The rows on screen, for a popup to put back when it closes.
fn covered_rows(
    screen: &Screen,
    history_view: &crate::terminal::transcript_pager::HistoryView,
    above: &crate::terminal::scrollback::Scrollback,
    lines: &[DisplayLine],
    rows: u16,
) -> Vec<String> {
    let composer: Vec<String> = lines.iter().map(|(text, _)| text.clone()).collect();
    if history_view.active() {
        return history_view.screen_rows(rows as usize, &composer);
    }
    let origin = screen.top.unwrap_or(0);
    let mut background =
        above.screen(screen.transcript_end.unwrap_or(origin as usize) as u16, rows);
    for (index, text) in composer.into_iter().enumerate() {
        if let Some(row) = background.get_mut(origin as usize + index) {
            *row = text;
        }
    }
    background
}

pub(crate) fn history_position_label(index: usize, total: usize) -> Option<String> {
    (total > 0 && index < total).then(|| format!("History {}/{total}", index + 1))
}

pub(crate) fn top_border_with_label(
    width: usize,
    history: Option<&str>,
    note: Option<&crate::terminal::status_bar::ContextNote>,
    color: bool,
) -> String {
    // Lay out whole labels in display cells, before adding any style escapes.
    let right = note.map_or(0, |note| note.text.width() + 4);
    if right + 2 > width {
        return "─".repeat(width);
    }
    let mut line = match history {
        Some(label) if !label.is_empty() && label.width() + 6 + right <= width => {
            format!("── {label} ")
        }
        _ => String::new(),
    };
    line.push_str(&"─".repeat(width - line.width() - right));
    if let Some(note) = note {
        if color {
            let tint = if note.warning {
                crossterm::style::Color::Yellow
            } else {
                crate::terminal::style::muted()
            };
            line.push_str(&format!(" {}{}{} ──", SetForegroundColor(tint), note.text, SetForegroundColor(crate::terminal::style::border())));
        } else {
            line.push_str(&format!(" {} ──", note.text));
        }
    }
    line
}

/// The idle prompt's footer: the permission status, the effort label, and the
/// background hint. The effort label is shortened so the hint always fits;
/// without a hint the footer is just the status and the effort.
pub(crate) fn status_footer(status: &str, effort: &str, label: Option<&str>, width: usize) -> String {
    let Some(label) = label else {
        return format!("{status} {effort}");
    };
    let suffix = format!(" \u{b7} {label}");
    if status.width() + 1 + effort.width() + suffix.width() <= width {
        return format!("{status} {effort}{suffix}");
    }
    // Leave room for the hint and the ellipsis; a sliver of effort is useless.
    let room = width.saturating_sub(status.width() + 1 + suffix.width());
    if room < 4 {
        return format!("{status}{suffix}");
    }
    let mut shortened = String::new();
    let mut used = 0;
    for c in effort.chars() {
        let c_width = c.width().unwrap_or(0);
        if used + c_width + 1 > room {
            break;
        }
        shortened.push(c);
        used += c_width;
    }
    format!("{status} {shortened}\u{2026}{suffix}")
}

impl PromptEditor {
    pub fn set_permission_mode(&mut self, mode: String) {
        self.permission_mode = mode;
    }

    fn preserve_cycle_draft(&mut self, buffer: &Buffer) {
        self.pending_draft = buffer.chars.iter().collect();
        self.pending_cursor = Some(buffer.cursor);
        self.pending_paste = buffer.pastes.clone();
    }

    fn resume_buffer(&mut self) -> Buffer {
        let mut buffer = Buffer::default();
        buffer.set(&std::mem::take(&mut self.pending_draft));
        if let Some(cursor) = self.pending_cursor.take() {
            buffer.cursor = cursor.min(buffer.chars.len());
        }
        buffer.pastes = std::mem::take(&mut self.pending_paste);
        buffer
    }

    pub fn set_notices(&mut self, notices: std::sync::mpsc::Receiver<String>) {
        self.notices = Some(notices);
    }
    pub fn set_workspace(&mut self, workspace: std::path::PathBuf) {
        if self.workspace.as_ref() != Some(&workspace) {
            self.workspace = Some(workspace);
            self.files = None;
        }
    }
    pub fn set_vim(&mut self, on: bool) {
        self.vim = on;
    }
    pub fn set_background(&mut self, shells: usize, monitors: usize, crons: usize) {
        self.shells = shells;
        self.monitors = monitors;
        self.crons = crons;
    }
    pub fn set_background_counter(
        &mut self,
        counter: Box<dyn Fn() -> (usize, usize, usize) + Send>,
    ) {
        self.background_counter = Some(counter);
    }
    /// Refresh the footer's background counts once a second, also when none are
    /// shown yet: shells and monitors start during turns, after the prompt took
    /// its counts, and the footer must pick them up without any input.
    /// Returns whether the counts changed.
    fn poll_background(
        &mut self,
        last: &mut std::time::Instant,
        now: std::time::Instant,
    ) -> bool {
        if now.saturating_duration_since(*last) < std::time::Duration::from_secs(1) {
            return false;
        }
        *last = now;
        let Some(counter) = &self.background_counter else {
            return false;
        };
        let (shells, monitors, crons) = counter();
        let changed = (shells, monitors, crons) != (self.shells, self.monitors, self.crons);
        self.shells = shells;
        self.monitors = monitors;
        self.crons = crons;
        changed
    }
    pub fn set_subagents(
        &mut self,
        context: deepseek_code_core::services::ServiceContext,
        session: String,
    ) {
        self.subagent_context = Some((context, session));
    }

    pub fn set_agent_details(&mut self, details: Box<dyn Fn(&crate::background_commands::HistoryAddress) -> String + Send>) {
        self.agent_details = Some(details);
    }

    pub fn set_agent_rows(
        &mut self,
        rows: Box<dyn Fn() -> (usize, Vec<crate::background_commands::Agent>) + Send>,
    ) {
        self.agent_rows = Some(rows);
    }

    /// One poll of the idle row callback: the background count drives the
    /// terminal title, while every row (background jobs and foreground
    /// children) fills the panel above the editor.
    fn poll_agent_rows(
        &self,
        width: usize,
    ) -> Option<(bool, Vec<crate::background_commands::Agent>, Vec<String>)> {
        let (background, records) = self.agent_rows.as_ref()?();
        crate::terminal::title::background(background > 0);
        let lines = crate::background_commands::agent_rows(&records, width);
        Some((background > 0, records, lines))
    }
    pub fn set_effort_control(
        &mut self,
        label: std::sync::Arc<std::sync::Mutex<Option<String>>>,
        steps: tokio::sync::mpsc::UnboundedSender<bool>,
    ) {
        self.effort_control = Some((label, steps));
    }

    pub fn set_status_bar_shared(
        &mut self,
        data: std::sync::Arc<std::sync::Mutex<Option<crate::terminal::status_bar::StatusBarData>>>,
    ) {
        self.status_bar = Some(data);
    }
    pub fn set_todos(&mut self, todos: Box<dyn Fn() -> Vec<(String, String)> + Send>) {
        self.todos = Some(todos);
    }
    fn read_todos(&self) -> Vec<(String, String)> {
        self.todos.as_ref().map(|read| read()).unwrap_or_default()
    }
    pub fn set_suggestions(
        &mut self,
        suggestions: std::sync::mpsc::Receiver<Option<crate::prompt_suggestion::Ghost>>,
    ) {
        self.suggestions = Some(suggestions);
    }
    pub fn set_keybindings(&mut self, bindings: crate::keybindings::Keybindings) {
        self.keybindings = bindings;
    }
    pub fn set_draft(&mut self, draft: String) {
        self.restore_pending(draft.into());
    }
    pub(super) fn restore_pending(&mut self, draft: super::PendingDraft) {
        self.pending_draft = draft.text;
        self.pending_cursor = draft.cursor;
        self.pending_paste = draft.pastes;
        self.paste_warning = None;
    }
    /// Adds text at the cursor of the draft kept for the next prompt.
    pub(super) fn insert_into_draft(&mut self, input: &super::WatchedInput) {
        if input.text.is_empty() {
            return;
        }
        let mut buffer = self.resume_buffer();
        let mut from = 0;
        for span in &input.pastes {
            buffer.insert(&input.text[from..span.start]);
            if let Some(warning) = buffer.paste(&input.text[span.clone()]) {
                self.paste_warning = Some(warning);
            }
            from = span.end;
        }
        buffer.insert(&input.text[from..]);
        self.preserve_cycle_draft(&buffer);
    }
    pub fn set_commands(&mut self, commands: Vec<(String, String)>) {
        self.commands = commands;
    }
    pub fn set_provider_ids(&mut self, ids: Vec<String>) {
        self.provider_ids = ids;
    }
    pub fn set_panel(&mut self, details: Vec<(String, String)>, expanded: bool) {
        self.set_details(details);
        self.details.expanded = expanded;
    }

    pub fn set_details(&mut self, details: Vec<(String, String)>) {
        self.details = DetailsPanel {
            entries: details,
            ..Default::default()
        };
    }
    pub fn set_transcript(
        &mut self,
        source: Option<crate::repl::TranscriptSource>,
        lines: Vec<crate::terminal::change_view::Line>,
    ) {
        self.transcript_source = source;
        self.transcript = lines;
        self.transcript_printed = false;
    }
    pub fn set_history(&mut self, history: Vec<String>) {
        self.after_command = history.last().is_some_and(|line| line.trim_start().starts_with('/'));
        self.history = history;
    }
    /// Adds what was sent during the last turn to the lines Up recalls.
    pub fn recall_lines(&mut self, lines: Vec<String>) {
        self.history = lines;
    }
    pub fn readline(&mut self, prompt: &str) -> io::Result<Option<super::PromptEvent>> {
        self.readline_until(prompt, &std::sync::atomic::AtomicBool::new(false))
    }

    /// Like `readline`, but returns `WouldBlock` once `yielded` is set,
    /// keeping the unfinished text as the next prompt's draft.
    pub fn readline_until(
        &mut self,
        prompt: &str,
        yielded: &std::sync::atomic::AtomicBool,
    ) -> io::Result<Option<super::PromptEvent>> {
        terminal::enable_raw_mode()?;
        let mut raw = RawMode { exiting: false };
        let result = self.readline_raw(prompt, yielded);
        raw.exiting = match &result {
            Ok(None) => true,
            Ok(Some(super::PromptEvent::Line(line))) => !should_handoff_submit(line),
            Err(err) => !matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted),
            _ => false,
        };
        result
    }
}
#[cfg(test)]
#[path = "editor/mention_tests.rs"]
mod mention_tests;

#[cfg(test)]
#[path = "editor/tests.rs"]
mod tests;

/// $VISUAL, $EDITOR or vi, for Ctrl+G.
fn external_editor() -> String {
    std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .ok()
        .and_then(|editor| {
            editor
                .split_whitespace()
                .next()
                .map(|name| name.rsplit(['/', '\\']).next().unwrap_or(name).to_owned())
        })
        .unwrap_or_else(|| "vi".into())
}

/// Ctrl+G: the input in an external editor, as in the reference CLI.
pub(crate) fn edit_externally(text: &str) -> io::Result<String> {
    use std::io::Write as _;
    let mut file = tempfile::Builder::new()
        .prefix("dcl-prompt-")
        .suffix(".md")
        .tempfile()?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".into());
    let mut parts = editor.split_whitespace();
    let program = parts.next().unwrap_or("vi").to_owned();
    terminal::disable_raw_mode()?;
    let status = std::process::Command::new(&program)
        .args(parts)
        .arg(file.path())
        .status();
    terminal::enable_raw_mode()?;
    match status {
        Ok(_) => Ok(std::fs::read_to_string(file.path())?
            .trim_end_matches('\n')
            .to_owned()),
        Err(error) => {
            eprint!("Could not open {program}: {error}\r\n");
            Ok(text.to_owned())
        }
    }
}

/// Ctrl+Z: stop like a shell job until `fg`, as in the reference CLI.
fn suspend_process() -> io::Result<()> {
    terminal::disable_raw_mode()?;
    eprintln!("DeepSeek Code has been suspended. Run `fg` to bring DeepSeek Code back.");
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .arg("-TSTP")
            .arg(std::process::id().to_string())
            .status();
    }
    terminal::enable_raw_mode()?;
    Ok(())
}
