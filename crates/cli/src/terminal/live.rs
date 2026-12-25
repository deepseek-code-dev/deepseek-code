//! One terminal owner while a model turn runs. The idle editor is inactive.
mod choice;
mod controls;
mod event_loop;
mod frame;
mod inspection;
mod lines;
mod state;
mod turn_display;
use choice::*;
use controls::*;
use event_loop::*;
use frame::*;
use inspection::*;
use lines::*;
use state::*;
pub use controls::{LiveControls, LiveTurn};
pub(crate) use controls::CancelAtInput;
pub(super) use event_loop::{agent_panel_hit, AgentPanelHit};
pub(super) use inspection::draw_inspection;
pub(crate) use inspection::show_inspection;
pub use turn_display::TurnDisplay;

use super::change_view;
use super::tool_view::Gathering;
use crate::background_commands::panel as tasks_panel;
#[cfg(test)]
use crate::fixture_sql::FixtureSql;
use crossterm::{
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton,
        MouseEventKind,
    },
    execute, terminal,
};
use serde_json::Value;
use std::{
    io::{self, IsTerminal, Write},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc as async_mpsc, oneshot};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub enum Action {
    GoalDecision { id: String, approved: bool },
    CyclePermission,
    Submit(String),
    Queue(String),
    SideQuestion(String),
    McpMenu(crate::mcp_menu::McpMenuRequest),
    Cancel,
    Detach,
    Resume(String),
    Draft(super::input::PendingDraft),
    /// Up in an empty input while messages wait: take them back to edit.
    EditQueued,
    /// Ctrl+B during a Bash call: it continues in the background.
    BackgroundShell(String),
    /// ctrl+x ctrl+s: deliver waiting messages now, moving a running Bash
    /// call to the background so the turn reaches its next boundary.
    SendNow,
}
mod pacer;

enum Update {
    PanelClient(tasks_panel::Client),
    GoalProposal(Option<(String, String)>),
    PermissionMode(String),
    Text(String),
    Notice(String),
    Inspection(String, String),
    Copy(String, String, String),
    Styled(Vec<change_view::Line>),
    FileSummary(Vec<change_view::Line>, Vec<super::file_review::File>),
    /// A tool result with hidden lines: the short form to show, and the full
    /// one when the terminal reports a click (Shift-drag still lets the
    /// terminal select text). Ctrl+O lists the full
    /// text without a click.
    Expandable(Vec<change_view::Line>, Vec<change_view::Line>),
    /// A call started: its header, shown as `○ Bash(ls)  ⎿  Running…`, and
    /// whether it runs a shell command.
    ToolStarted(String, change_view::Line, bool),
    BashExecution(String, Execution),
    ShellCommand(String, Vec<change_view::Line>),
    /// A call finished: its result replaces the running form in one frame,
    /// with the full form a click shows when there is one.
    Finished(
        String,
        String,
        bool,
        Vec<change_view::Line>,
        Option<Vec<change_view::Line>>,
    ),
    BackgroundFinished(
        String,
        String,
        bool,
        Vec<change_view::Line>,
        Vec<change_view::Line>,
        super::tool_view::ShellReceipt,
    ),
    /// The session's working directory, shown in the footer.
    Workspace(std::path::PathBuf),
    ShellContext(
        std::path::PathBuf,
        String,
        Option<deepseek_code_core::db::session_store::SessionDb>,
        Option<crate::background_commands::BackgroundCounts>,
    ),
    StatusBar(super::status_bar::StatusBarData),
    ContextUsage(u64),
    Activity(String),
    Phase(Phase),
    HookActivity(Option<String>),
    Usage(Value),
    Question(String, oneshot::Sender<String>),
    Choice(Vec<change_view::Line>, String, Vec<String>, Option<String>, oneshot::Sender<String>),
    QuestionChoice(String, Vec<String>, Vec<Vec<change_view::Line>>, bool, oneshot::Sender<String>),
    Detail(String, String, String),
    Thinking(String, Option<super::tool_view::Role>),
    /// A read-only call joins, finishes or leaves the folded summary line.
    Group(String, Gathering, String, GroupStep),
    /// Other tool output follows; the summary line is final.
    GroupEnd,
    /// Messages sent during the turn that the model has not read yet.
    Queued(Vec<String>),
    /// Background shells still running when the turn ends.
    Shells(usize),
    /// Background agents still running when the turn ends.
    Agents(usize),
    AgentProgress(Option<crate::background_commands::HistoryAddress>, String, String, String),
    /// The todo list ctrl+t shows, as (content, status).
    Todos(Vec<(String, String)>),
    /// The conversation before this turn, for the Ctrl+O transcript.
    Transcript(Vec<change_view::Line>),
    PinnedPrompt(String),
    /// A queued message the model has now read.
    QueuedDelivered(String),
    SetDraft(String),
    McpMenu(crate::mcp_menu::McpMenuUpdate),
    /// The worker still owns these calls after the frontend detaches.
    DetachPending,
    Stop {
        error: Option<String>,
        restart_continue: bool,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroupStep {
    Start,
    Done,
    Failed,
}
/// Consecutive read-only calls shown as one line, as in the reference CLI's
/// "Searched for 2 patterns". File reads keep their own named tool blocks.
struct Group {
    calls: Vec<(String, Gathering, bool)>,
    /// The latest call, shown under the line while the group grows.
    hint: String,
}
#[derive(Default, Clone)]
struct Draft {
    pastes: super::paste_input::Pastes,
    characters: Vec<char>,
    cursor: usize,
}
impl Draft {
    fn into_pending(self) -> super::input::PendingDraft {
        super::input::PendingDraft {
            text: self.characters.into_iter().collect(),
            cursor: Some(self.cursor),
            pastes: self.pastes,
        }
    }
    fn insert_paste(&mut self, text: &str) -> Option<String> {
        self.pastes
            .paste(&mut self.characters, &mut self.cursor, text)
    }
    fn insert(&mut self, text: &str) {
        self.pastes
            .insert(&mut self.characters, &mut self.cursor, text);
    }
    fn cut(&mut self, range: std::ops::Range<usize>) -> String {
        self.pastes.delete(range.clone());
        self.characters.drain(range).collect()
    }
    fn take(&mut self) -> String {
        self.pastes = Default::default();
        self.cursor = 0;
        std::mem::take(&mut self.characters).into_iter().collect()
    }
    fn set(&mut self, text: &str) {
        self.pastes = Default::default();
        self.characters.clear();
        self.cursor = 0;
        self.insert(text);
    }
    /// The input box rows, prompt included, with the cursor's row among them and
    /// its column. Tall text scrolls with the cursor, as at the idle prompt.
    fn rows(&self, prompt: &str, width: usize) -> (Vec<String>, usize, usize) {
        let prompt_width = prompt.chars().count();
        let (shown, cursor) = self.pastes.display(&self.characters, self.cursor);
        let (rows, positions) = super::prompt_display::layout(prompt, &shown, width.max(4));
        let (row, cell) = positions.get(cursor).copied().unwrap_or((0, prompt_width));
        let shown = super::prompt_display::viewport(rows.len().max(1), row, MAX_DRAFT_ROWS);
        (rows.get(shown.clone()).map(<[String]>::to_vec).unwrap_or_default(), row - shown.start, cell)
    }
    fn move_row(&mut self, down: bool) -> bool {
        let width = (crate::terminal::size().0 as usize).saturating_sub(1).max(4);
        let prompt = format!("{} ", crate::terminal::prompt_glyph());
        let Some(cursor) = super::prompt_display::vertical_cursor(&prompt, &self.characters, self.cursor, width, down) else {
            return false;
        };
        self.cursor = cursor;
        true
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod completion_tests;

#[cfg(test)]
mod mcp_started_tests;

#[cfg(test)]
mod running_status_tests;

#[cfg(test)]
mod golden;
