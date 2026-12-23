//! The `/orchestration` panel, modeled on `/mode`: choose how this session
//! coordinates other sessions, and edit the models each way uses.
use crate::mode_panel::{pad_display, panel_header_lines, search_box_lines};
use crate::session::Session;
use crate::terminal::input::editor::{clipped, DisplayLine, TextStyle};
use crate::terminal::panel::PanelScreen;
use crate::terminal::paste_input::Reader;
use anyhow::{bail, Result};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use deepseek_code_core::{
    db::session_store::settings::{CHECKPOINT_SESSION_MODEL, CHECKPOINT_TASK},
    orchestration::checkpoint::{config::EFFORTS, CheckpointConfig, RoleModel},
    runtime::RuntimePaths,
    super_agent::{config::AgentsConfig, role, Role, SuperAgentConfig},
};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

pub(crate) const USAGE: &str = "Usage: /orchestration [list|use off|super-agent|checkpoint]";
const CHOICES: [Role; 3] = [Role::Agent, Role::Router, Role::Supervisor];
const CALL_STEPS: [u32; 8] = [3, 5, 8, 10, 15, 20, 30, 50];
const BUDGET_STEPS: [u32; 7] = [50, 100, 200, 300, 500, 1000, 2000];
const BUDGET_MAX: u32 = 100_000;

fn id(role: Role) -> &'static str {
    match role {
        Role::Agent => "off",
        Role::Router => "super-agent",
        Role::Supervisor => "checkpoint",
    }
}

fn name(role: Role) -> &'static str {
    match role {
        Role::Agent => "Off",
        Role::Router => "Super Agent",
        Role::Supervisor => "Checkpoint",
    }
}

fn parse(text: &str) -> Result<Role> {
    match CHOICES.into_iter().find(|role| id(*role) == text) {
        Some(role) => Ok(role),
        None => bail!("Unknown orchestration: {text}. {USAGE}"),
    }
}

fn short_model(model: Option<&str>, fallback: &str) -> String {
    model.map_or_else(
        || fallback.to_owned(),
        |model| model.split_once("::").map_or(model, |(_, id)| id).to_owned(),
    )
}

fn role_summary(role: &RoleModel) -> String {
    let model = short_model(role.model.as_deref(), "session model");
    match &role.effort {
        Some(effort) => format!("{model} {effort}"),
        None => model,
    }
}

fn detail(role: Role, checkpoint: &CheckpointConfig, members: &AgentsConfig) -> String {
    match role {
        Role::Agent => "one model does the work".into(),
        Role::Router => {
            let tester = if members.tester.enabled {
                short_model(members.tester.model.as_deref(), "inherit")
            } else {
                "off".into()
            };
            format!(
                "Coder {} \u{b7} Reviewer {} \u{b7} Tester {tester}",
                short_model(members.coder.model.as_deref(), "inherit"),
                short_model(members.reviewer.model.as_deref(), "inherit"),
            )
        }
        Role::Supervisor => format!(
            "Supervisor {} \u{b7} Operator {} \u{b7} {}",
            role_summary(&checkpoint.supervisor),
            role_summary(&checkpoint.operator),
            checkpoint
                .calls_per_check
                .map_or("check when done".into(), |calls| format!("check every {calls} calls"))
        ),
    }
}

/// `●━━━━●━━━━◉────○────○`: the stops up to the chosen level are filled. No
/// stop is filled while the model's default applies.
fn effort_slider(effort: Option<&str>) -> String {
    let chosen = EFFORTS.iter().position(|level| Some(*level) == effort);
    let mut text = String::new();
    for index in 0..EFFORTS.len() {
        let before = chosen.is_some_and(|chosen| index < chosen);
        text.push(match chosen {
            Some(chosen) if chosen == index => '\u{25c9}',
            _ if before => '\u{25cf}',
            _ => '\u{25cb}',
        });
        if index + 1 < EFFORTS.len() {
            text.push_str(&if before { "\u{2501}" } else { "\u{2500}" }.repeat(4));
        }
    }
    text
}

fn step_effort(effort: &mut Option<String>, forward: bool) {
    let current = EFFORTS
        .iter()
        .position(|level| Some(*level) == effort.as_deref())
        .map_or(0, |index| index + 1);
    let next = if forward {
        (current + 1).min(EFFORTS.len())
    } else {
        current.saturating_sub(1)
    };
    *effort = next.checked_sub(1).map(|index| EFFORTS[index].to_owned());
}

fn step_number(value: &mut u32, steps: &[u32], forward: bool) {
    let next = if forward {
        steps.iter().find(|step| **step > *value)
    } else {
        steps.iter().rev().find(|step| **step < *value)
    };
    *value = next.copied().unwrap_or(*value);
}

/// Off lies between the last step and the first.
fn step_checks(value: &mut Option<u32>, forward: bool) {
    let (first, last) = (CALL_STEPS[0], CALL_STEPS[CALL_STEPS.len() - 1]);
    *value = match *value {
        None => Some(if forward { first } else { last }),
        Some(calls) if forward && calls >= last || !forward && calls <= first => None,
        Some(mut calls) => {
            step_number(&mut calls, &CALL_STEPS, forward);
            Some(calls)
        }
    };
}

/// The step below the first is no limit.
fn step_budget(value: &mut Option<u32>, forward: bool) {
    *value = match value {
        None => forward.then_some(BUDGET_STEPS[0]),
        Some(budget) if forward || *budget > BUDGET_STEPS[0] => {
            step_number(budget, &BUDGET_STEPS, forward);
            Some(*budget)
        }
        Some(_) => None,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cell {
    SupervisorModel,
    SupervisorEffort,
    OperatorModel,
    OperatorEffort,
    Calls,
    Budget,
    Coder,
    Reviewer,
    TesterEnabled,
    Tester,
}

impl Cell {
    fn is_model(self) -> bool {
        use Cell::*;
        matches!(self, SupervisorModel | OperatorModel | Coder | Reviewer | Tester)
    }
}

/// The rows of an editor. Tab moves between the cells of one row.
fn cells(role: Role) -> &'static [&'static [Cell]] {
    use Cell::*;
    match role {
        Role::Supervisor => &[
            &[SupervisorModel, SupervisorEffort],
            &[OperatorModel, OperatorEffort],
            &[Calls],
            &[Budget],
        ],
        Role::Router => &[&[Coder], &[Reviewer], &[TesterEnabled], &[Tester]],
        Role::Agent => &[],
    }
}

#[derive(Debug, Default)]
struct ModelList {
    filter: String,
    cursor: usize,
}

#[derive(Debug)]
struct Editor {
    role: Role,
    row: usize,
    column: usize,
    models: Option<ModelList>,
}

impl Editor {
    fn new(role: Role) -> Self {
        Self {
            role,
            row: 0,
            column: 0,
            models: None,
        }
    }

    fn cell(&self) -> Cell {
        let row = cells(self.role)[self.row];
        row[self.column.min(row.len() - 1)]
    }
}

struct Panel {
    active: Role,
    selected: usize,
    editor: Option<Editor>,
    notice: Option<String>,
    checkpoint: CheckpointConfig,
    members: AgentsConfig,
    saved: (CheckpointConfig, AgentsConfig),
    /// `provider::model`, the session's provider first.
    models: Vec<String>,
    /// Super Agent members use the Router's provider.
    provider_models: Vec<String>,
}

enum Step {
    Stay,
    Save,
    Use(Role),
    Close,
}

impl Panel {
    fn value(&self, cell: Cell) -> Option<&str> {
        match cell {
            Cell::SupervisorModel => self.checkpoint.supervisor.model.as_deref(),
            Cell::OperatorModel => self.checkpoint.operator.model.as_deref(),
            Cell::SupervisorEffort => self.checkpoint.supervisor.effort.as_deref(),
            Cell::OperatorEffort => self.checkpoint.operator.effort.as_deref(),
            Cell::Coder => self.members.coder.model.as_deref(),
            Cell::Reviewer => self.members.reviewer.model.as_deref(),
            Cell::Tester => self.members.tester.model.as_deref(),
            Cell::Calls | Cell::Budget | Cell::TesterEnabled => None,
        }
    }

    fn set_model(&mut self, cell: Cell, model: Option<String>) {
        match cell {
            Cell::SupervisorModel => self.checkpoint.supervisor.model = model,
            Cell::OperatorModel => self.checkpoint.operator.model = model,
            Cell::Coder => self.members.coder.model = model,
            Cell::Reviewer => self.members.reviewer.model = model,
            Cell::Tester => self.members.tester.model = model,
            _ => {}
        }
    }

    /// The choices of a model cell; `None` follows the session.
    fn model_choices(&self, cell: Cell) -> Vec<Option<&str>> {
        let models = match cell {
            Cell::SupervisorModel | Cell::OperatorModel => &self.models,
            _ => &self.provider_models,
        };
        std::iter::once(None)
            .chain(models.iter().map(|model| Some(model.as_str())))
            .collect()
    }

    fn model_label(cell: Cell, model: Option<&str>) -> String {
        match (model, cell) {
            (Some(model), _) => model.replacen("::", ":", 1),
            (None, Cell::SupervisorModel | Cell::OperatorModel) => "session model".into(),
            (None, _) => "inherit".into(),
        }
    }

    fn filtered(&self, cell: Cell, filter: &str) -> Vec<Option<String>> {
        let filter = filter.trim().to_lowercase();
        self.model_choices(cell)
            .into_iter()
            .filter(|model| Self::model_label(cell, *model).to_lowercase().contains(&filter))
            .map(|model| model.map(str::to_owned))
            .collect()
    }

    fn adjust(&mut self, cell: Cell, forward: bool) {
        match cell {
            Cell::SupervisorEffort => step_effort(&mut self.checkpoint.supervisor.effort, forward),
            Cell::OperatorEffort => step_effort(&mut self.checkpoint.operator.effort, forward),
            Cell::Calls => step_checks(&mut self.checkpoint.calls_per_check, forward),
            Cell::Budget => step_budget(&mut self.checkpoint.max_calls, forward),
            Cell::TesterEnabled => self.members.tester.enabled = !self.members.tester.enabled,
            _ => {
                let choices = self.model_choices(cell);
                let current = self.value(cell);
                let index = choices.iter().position(|model| *model == current).unwrap_or(0);
                let count = choices.len();
                let next = if forward { index + 1 } else { index + count - 1 } % count;
                let next = choices[next].map(str::to_owned);
                self.set_model(cell, next);
            }
        }
    }

    fn key(&mut self, code: KeyCode, control: bool) -> Step {
        self.notice = None;
        match &self.editor {
            None => self.overview_key(code),
            Some(editor) if editor.models.is_some() => {
                self.models_key(code, control);
                Step::Stay
            }
            Some(_) => self.editor_key(code, control),
        }
    }

    fn overview_key(&mut self, code: KeyCode) -> Step {
        let role = CHOICES[self.selected];
        match code {
            KeyCode::Esc => return Step::Close,
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(CHOICES.len() - 1),
            KeyCode::Enter => return Step::Use(role),
            KeyCode::Tab | KeyCode::Right if !cells(role).is_empty() => {
                self.editor = Some(Editor::new(role));
            }
            _ => {}
        }
        Step::Stay
    }

    fn editor_key(&mut self, code: KeyCode, control: bool) -> Step {
        let Some(editor) = &mut self.editor else {
            return Step::Stay;
        };
        let rows = cells(editor.role);
        let cell = editor.cell();
        match code {
            KeyCode::Esc => {
                // Unsaved edits are dropped, as in /mode.
                (self.checkpoint, self.members) = self.saved.clone();
                self.editor = None;
            }
            KeyCode::Char('s' | 'S') if control => return Step::Save,
            KeyCode::Char('u' | 'U') if control => return Step::Use(editor.role),
            KeyCode::Up => editor.row = editor.row.saturating_sub(1),
            KeyCode::Down => editor.row = (editor.row + 1).min(rows.len() - 1),
            KeyCode::Tab | KeyCode::BackTab => {
                let columns = rows[editor.row].len();
                editor.column = (editor.column.min(columns - 1) + 1) % columns;
            }
            KeyCode::Enter if cell.is_model() => {
                let current = self.value(cell).map(str::to_owned);
                let cursor = self
                    .model_choices(cell)
                    .iter()
                    .position(|model| *model == current.as_deref())
                    .unwrap_or(0);
                if let Some(editor) = &mut self.editor {
                    editor.models = Some(ModelList {
                        filter: String::new(),
                        cursor,
                    });
                }
            }
            // A budget can also be typed. Without digits there is no limit.
            KeyCode::Char(digit @ '0'..='9') if cell == Cell::Budget => {
                let digit = digit as u32 - '0' as u32;
                let typed = self.checkpoint.max_calls.unwrap_or(0) * 10 + digit;
                if (1..=BUDGET_MAX).contains(&typed) {
                    self.checkpoint.max_calls = Some(typed);
                }
            }
            KeyCode::Backspace if cell == Cell::Budget => {
                let left = self.checkpoint.max_calls.map_or(0, |max| max / 10);
                self.checkpoint.max_calls = (left > 0).then_some(left);
            }
            KeyCode::Left => self.adjust(cell, false),
            KeyCode::Right | KeyCode::Char(' ') | KeyCode::Enter => self.adjust(cell, true),
            _ => {}
        }
        Step::Stay
    }

    fn models_key(&mut self, code: KeyCode, control: bool) {
        let Some(editor) = &self.editor else { return };
        let cell = editor.cell();
        let filter = editor.models.as_ref().map_or("", |list| list.filter.as_str());
        let choices = self.filtered(cell, filter);
        let last = choices.len().saturating_sub(1);
        let Some(slot) = self.editor.as_mut().map(|editor| &mut editor.models) else {
            return;
        };
        let Some(list) = slot else { return };
        match code {
            KeyCode::Esc => *slot = None,
            KeyCode::Up => list.cursor = list.cursor.min(last).saturating_sub(1),
            KeyCode::Down => list.cursor = (list.cursor + 1).min(last),
            KeyCode::Enter => {
                let chosen = choices.into_iter().nth(list.cursor.min(last));
                *slot = None;
                if let Some(model) = chosen {
                    self.set_model(cell, model);
                }
            }
            KeyCode::Backspace => {
                list.filter.pop();
                list.cursor = 0;
            }
            KeyCode::Char(ch) if !control => {
                list.filter.push(ch);
                list.cursor = 0;
            }
            _ => {}
        }
    }

    fn paste(&mut self, text: &str) {
        if let Some(list) = self.editor.as_mut().and_then(|editor| editor.models.as_mut()) {
            list.filter.extend(text.chars().filter(|ch| !ch.is_control()));
            list.cursor = 0;
        }
    }

    fn save(&mut self, paths: &RuntimePaths) -> Result<()> {
        if self.checkpoint != self.saved.0 {
            self.checkpoint.save(&paths.data_dir)?;
            self.saved.0 = self.checkpoint.clone();
        }
        if self.members != self.saved.1 {
            let context = crate::services::context(paths)?;
            let model = |model: &Option<String>| model.clone().unwrap_or_else(|| "inherit".into());
            let (new, old) = (&self.members, &self.saved.1);
            for (field, value, before) in [
                ("coder.model", model(&new.coder.model), model(&old.coder.model)),
                ("reviewer.model", model(&new.reviewer.model), model(&old.reviewer.model)),
                ("tester.model", model(&new.tester.model), model(&old.tester.model)),
                ("tester.enabled", new.tester.enabled.to_string(), old.tester.enabled.to_string()),
            ] {
                if value != before {
                    SuperAgentConfig::set_member(&context, field, &value)?;
                }
            }
            self.saved.1 = self.members.clone();
        }
        Ok(())
    }

    fn render(&self, cols: usize, rows: usize) -> (Vec<DisplayLine>, Option<(usize, usize)>) {
        let width = cols.saturating_sub(1).max(40);
        let mut lines = panel_header_lines("orchestration", name(self.active), width);
        let mut cursor = None;
        match &self.editor {
            None => self.render_overview(&mut lines, width),
            Some(editor) => match &editor.models {
                Some(list) => {
                    let (search, row, column) = search_box_lines(&list.filter, width);
                    cursor = Some((lines.len() + row, column));
                    lines.extend(search);
                    self.render_models(&mut lines, editor.cell(), list, width, rows.max(12));
                }
                None => cursor = self.render_editor(&mut lines, editor, width),
            },
        }
        (lines, cursor)
    }

    fn footer(&self, lines: &mut Vec<DisplayLine>, text: &str, width: usize) {
        lines.push((String::new(), TextStyle::Plain));
        if let Some(notice) = &self.notice {
            lines.push((clipped(&format!("  {notice}"), width), TextStyle::Selected));
        }
        lines.push((clipped(&format!("  {text}"), width), TextStyle::Muted));
    }

    fn render_overview(&self, lines: &mut Vec<DisplayLine>, width: usize) {
        lines.push((String::new(), TextStyle::Plain));
        for (index, role) in CHOICES.into_iter().enumerate() {
            let selected = index == self.selected;
            let arrow = if selected { ">" } else { " " };
            let mark = if role == self.active { "\u{2022}" } else { " " };
            let label = pad_display(&format!("{arrow} {mark} {}", name(role)), 18);
            let text = format!("{label}{}", detail(role, &self.checkpoint, &self.members));
            let style = if selected { TextStyle::Selected } else { TextStyle::Plain };
            lines.push((clipped(&text, width), style));
        }
        let edit = if cells(CHOICES[self.selected]).is_empty() { "" } else { "Tab/\u{2192} edit \u{b7} " };
        self.footer(
            lines,
            &format!("\u{2191}\u{2193} select \u{b7} Enter use \u{b7} {edit}Esc close"),
            width,
        );
    }

    /// The focused value stands between arrows, so it reads as adjustable.
    fn framed(text: &str, focused: bool) -> String {
        if focused {
            format!("\u{25c2} [{text}] \u{25b8}")
        } else {
            format!("   {text}   ")
        }
    }

    fn render_editor(
        &self,
        lines: &mut Vec<DisplayLine>,
        editor: &Editor,
        width: usize,
    ) -> Option<(usize, usize)> {
        let mut cursor = None;
        let about = match editor.role {
            Role::Supervisor => "The Supervisor plans, checks and accepts. The Operator does the work in one session.",
            _ => "The Router uses the session model. Members use a model of the same provider.",
        };
        lines.push((clipped(&format!("  {about}"), width), TextStyle::Muted));
        lines.push((String::new(), TextStyle::Plain));
        let model = |cell| Self::model_label(cell, self.value(cell));
        let widest = cells(editor.role)
            .iter()
            .flat_map(|row| row.iter().filter(|cell| cell.is_model()))
            .map(|cell| UnicodeWidthStr::width(model(*cell).as_str()))
            .max()
            .unwrap_or(0);
        // Leave room for the effort slider on an ordinary terminal.
        let room = if editor.role == Role::Supervisor { 62 } else { 24 };
        let model_width = widest.min(width.saturating_sub(room).max(12));
        for (index, row) in cells(editor.role).iter().enumerate() {
            let selected = index == editor.row;
            let label = match row[0] {
                Cell::SupervisorModel | Cell::SupervisorEffort => "Supervisor",
                Cell::OperatorModel | Cell::OperatorEffort => "Operator",
                Cell::Calls => "Check every",
                Cell::Budget => "Task budget",
                Cell::Coder => "Coder",
                Cell::Reviewer => "Reviewer",
                Cell::TesterEnabled => "Use Tester",
                Cell::Tester => "Tester",
            };
            let mut text = pad_display(&format!("{} {label}", if selected { ">" } else { " " }), 15);
            for cell in row.iter().copied() {
                let focused = selected && editor.cell() == cell;
                text.push_str(&match cell {
                    Cell::SupervisorEffort | Cell::OperatorEffort => {
                        let effort = self.value(cell);
                        let slider = effort_slider(effort);
                        let (left, right) = if focused { ("\u{25c2} ", " \u{25b8}") } else { ("  ", "  ") };
                        format!("  Effort {left}{slider}{right} {}", effort.unwrap_or("default"))
                    }
                    Cell::Calls => match self.checkpoint.calls_per_check {
                        Some(calls) => format!(
                            "{} Operator model calls",
                            Self::framed(&calls.to_string(), focused)
                        ),
                        None => format!("{} only when the Operator stops", Self::framed("off", focused)),
                    },
                    Cell::Budget => {
                        let value = self.checkpoint.max_calls.map(|max| max.to_string());
                        if focused {
                            let start = text.width() + "◂ [".width();
                            cursor =
                                Some((lines.len(), start + value.as_ref().map_or(0, String::len)));
                        }
                        match value {
                            Some(max) => {
                                format!("{} model calls, then pause", Self::framed(&max, focused))
                            }
                            None => Self::framed("unlimited", focused),
                        }
                    }
                    Cell::TesterEnabled => {
                        Self::framed(if self.members.tester.enabled { "on" } else { "off" }, focused)
                    }
                    _ => {
                        let shown = clipped(&model(cell), model_width);
                        pad_display(&Self::framed(&shown, focused), model_width + 6)
                    }
                });
            }
            let style = if selected { TextStyle::Selected } else { TextStyle::Plain };
            lines.push((clipped(text.trim_end(), width), style));
        }
        let mut hints = vec!["\u{2191}\u{2193} row"];
        if cells(editor.role)[editor.row].len() > 1 {
            hints.push("Tab model/effort");
        }
        hints.push("\u{2190}\u{2192} change");
        if editor.cell().is_model() {
            hints.push("Enter list");
        }
        if editor.cell() == Cell::Budget {
            hints.push("0-9 type");
        }
        hints.extend(["Ctrl+S save", "Ctrl+U save & use", "Esc back"]);
        self.footer(lines, &hints.join(" \u{b7} "), width);
        cursor
    }

    fn render_models(
        &self,
        lines: &mut Vec<DisplayLine>,
        cell: Cell,
        list: &ModelList,
        width: usize,
        height: usize,
    ) {
        let choices = self.filtered(cell, &list.filter);
        let cursor = list.cursor.min(choices.len().saturating_sub(1));
        if choices.is_empty() {
            lines.push(("  No models match.".into(), TextStyle::Muted));
        }
        let viewport = height.saturating_sub(lines.len() + 4).max(3);
        let scroll = (cursor + 1).saturating_sub(viewport);
        for (index, model) in choices.iter().enumerate().skip(scroll).take(viewport) {
            let selected = index == cursor;
            let arrow = if selected { ">" } else { " " };
            let mark = if model.as_deref() == self.value(cell) { "\u{2022}" } else { " " };
            let text = format!("{arrow} {mark} {}", Self::model_label(cell, model.as_deref()));
            let style = if selected { TextStyle::Selected } else { TextStyle::Plain };
            lines.push((clipped(&text, width), style));
        }
        self.footer(
            lines,
            "Type to filter \u{b7} \u{2191}\u{2193} select \u{b7} Enter choose \u{b7} Esc back",
            width,
        );
    }
}

fn load(paths: &RuntimePaths, session: &Session) -> Result<Panel> {
    let active = role::load(&session.selected_session()?, &session.id)?;
    let checkpoint = CheckpointConfig::load(&paths.data_dir)?;
    let members = SuperAgentConfig::load(&crate::services::context(paths)?)?.agents;
    let binding = session.binding_state();
    let mut providers: Vec<_> = binding.providers.iter().filter(|p| p.enabled).collect();
    providers.sort_by_key(|provider| provider.id != binding.provider_id);
    let enabled = |provider: &deepseek_code_core::native_engine::provider_manager::Provider| -> Vec<String> {
        provider.models.iter().filter(|m| m.enabled).map(|m| m.id.clone()).collect()
    };
    let provider_models = providers
        .first()
        .filter(|provider| provider.id == binding.provider_id)
        .map(|provider| enabled(provider))
        .unwrap_or_default();
    let models = providers
        .iter()
        .flat_map(|p| enabled(p).into_iter().map(|model| format!("{}::{model}", p.id)))
        .collect();
    Ok(Panel {
        active,
        selected: CHOICES.iter().position(|role| *role == active).unwrap_or(0),
        editor: None,
        notice: None,
        saved: (checkpoint.clone(), members.clone()),
        checkpoint,
        members,
        models,
        provider_models,
    })
}

/// Returns the orchestration to use, or `None` when the panel was closed.
fn choose(paths: &RuntimePaths, session: &Session) -> Result<Option<Role>> {
    let mut panel = load(paths, session)?;
    let mut screen = PanelScreen::enter()?;
    let mut reader = Reader::new()?;
    loop {
        let (cols, rows) = crate::terminal::size();
        let (lines, cursor) = panel.render(cols as usize, rows as usize);
        screen.frame.draw(&lines, cursor)?;
        let Some(event) = reader.next(Duration::from_millis(100))? else {
            continue;
        };
        let key = match event {
            Event::Resize(_, rows) => {
                screen.frame.resized(rows)?;
                continue;
            }
            Event::Paste(text) => {
                panel.paste(&text);
                continue;
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            _ => continue,
        };
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if control && key.code == KeyCode::Char('c') {
            return Ok(None);
        }
        match panel.key(key.code, control) {
            Step::Stay => {}
            Step::Close => return Ok(None),
            Step::Save => {
                panel.notice = Some(match panel.save(paths) {
                    Ok(()) => "Saved.".into(),
                    Err(error) => format!("{error:#}"),
                });
            }
            Step::Use(role) => match panel.save(paths) {
                Ok(()) => return Ok(Some(role)),
                Err(error) => panel.notice = Some(format!("{error:#}")),
            },
        }
    }
}

/// Switches the session and describes what applies now. Checkpoint puts the
/// Supervisor's model in place of the session's own, which is kept for an
/// Operator set to "session model" and comes back when Checkpoint is left.
pub(crate) async fn activate(
    paths: &RuntimePaths,
    session: &mut Session,
    role: Role,
) -> Result<String> {
    let shard = session.selected_session()?;
    let before = role::load(&shard, &session.id)?;
    let own = match before {
        Role::Supervisor => shard.read(|r| r.setting(CHECKPOINT_SESSION_MODEL))?,
        _ => None,
    };
    let supervisor = match role {
        Role::Supervisor => CheckpointConfig::load(&paths.data_dir)?.supervisor,
        _ => RoleModel::default(),
    };
    let overrides = supervisor != RoleModel::default();
    if overrides || own.is_some() {
        let binding = session.binding_state();
        let current = (binding.provider_id.as_str(), binding.model.as_str());
        let replaced = own.is_some();
        let own = match own {
            Some(own) => own,
            None => RoleModel {
                model: Some(format!("{}::{}", current.0, current.1)),
                effort: crate::session_commands::session_effort(session)?,
            },
        };
        let select = |target: &RoleModel| {
            target
                .selector()
                .filter(|chosen| *chosen != current)
                .map(|(provider, model)| crate::interactive_config::select(paths, provider, model))
                .transpose()
        };
        let selection = if supervisor.model.is_some() {
            select(&supervisor)?
        } else {
            // A model removed meanwhile must not keep Checkpoint on.
            select(&own).unwrap_or_default()
        };
        let effort = match &supervisor.effort {
            Some(effort) => Some(Some(effort.as_str())),
            None => replaced.then_some(own.effort.as_deref()),
        };
        if selection.is_some() || effort.is_some() {
            session.switch_with_effort(paths, selection, effort).await?;
        }
        shard.write(|w| {
            if overrides {
                w.set_setting(CHECKPOINT_SESSION_MODEL, &own)
            } else {
                w.clear_setting(CHECKPOINT_SESSION_MODEL)
            }
        })?;
    } else if role == Role::Supervisor {
        // Left by a Checkpoint that ended without this command.
        shard.write(|w| w.clear_setting(CHECKPOINT_SESSION_MODEL))?;
    }
    if role == Role::Router {
        session.activate_router_policy()?;
    }
    role::set(&session.store.db, &session.id, role)?;
    let model = session.binding_state().model.clone();
    Ok(match role {
        Role::Agent if before == Role::Agent => "Orchestration is off.".into(),
        Role::Agent => format!("Orchestration is off. This session continues with {model}."),
        Role::Router => "Orchestration: Super Agent. This session is the Router; Coder, Tester and Reviewer sessions do the work.".into(),
        Role::Supervisor => format!("Orchestration: Checkpoint. {model} is the Supervisor; the Operator does the work and is checked along the way."),
    })
}

pub(crate) async fn run(paths: &RuntimePaths, session: &mut Session) -> Result<Option<String>> {
    match choose(paths, session)? {
        Some(role) => activate(paths, session, role).await.map(Some),
        None => Ok(None),
    }
}

pub(crate) fn list(paths: &RuntimePaths, session: &Session) -> Result<String> {
    let panel = load(paths, session)?;
    Ok(CHOICES
        .map(|role| {
            let mark = if role == panel.active { "*" } else { " " };
            format!(
                "{mark} {} ({})  {}",
                id(role),
                name(role),
                detail(role, &panel.checkpoint, &panel.members)
            )
        })
        .join("\n"))
}

/// The text forms of `/orchestration`.
pub(crate) async fn command(
    paths: &RuntimePaths,
    session: &mut Session,
    argument: &str,
) -> Result<String> {
    let words: Vec<_> = argument.split_whitespace().collect();
    match words.as_slice() {
        [] | ["list"] => list(paths, session),
        ["use", choice] | [choice] => activate(paths, session, parse(choice)?).await,
        _ => bail!("{USAGE}"),
    }
}

/// The `/status` row, when this session coordinates others.
pub(crate) fn status(session: &Session) -> Result<Option<String>> {
    let shard = session.selected_session()?;
    let role = role::load(&shard, &session.id)?;
    if role == Role::Agent {
        return Ok(None);
    }
    let mut text = name(role).to_owned();
    if role.is_supervisor() {
        if let Some(task) = shard.read(|r| r.setting(CHECKPOINT_TASK))? {
            text.push_str(&format!(
                " \u{b7} task {} \u{b7} {} calls",
                task.status.label(),
                task.calls_label()
            ));
        }
    }
    Ok(Some(format!("{text} \u{b7} /orchestration")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel() -> Panel {
        let checkpoint = CheckpointConfig::default();
        let members = AgentsConfig::default();
        Panel {
            active: Role::Agent,
            selected: 0,
            editor: None,
            notice: None,
            saved: (checkpoint.clone(), members.clone()),
            checkpoint,
            members,
            models: vec!["zen::gpt-6".into(), "go::deepseek".into()],
            provider_models: vec!["gpt-6".into()],
        }
    }

    fn press(panel: &mut Panel, codes: &[KeyCode]) -> Step {
        let mut step = Step::Stay;
        for code in codes {
            step = panel.key(*code, false);
        }
        step
    }

    fn screen(panel: &Panel, cols: usize) -> Vec<String> {
        panel.render(cols, 24).0.into_iter().map(|(text, _)| text).collect()
    }

    #[test]
    fn the_slider_fills_up_to_the_chosen_level() {
        assert_eq!(effort_slider(Some("high")), "●━━━━●━━━━◉────○────○");
        assert_eq!(effort_slider(Some("max")), "●━━━━●━━━━●━━━━●━━━━◉");
        assert_eq!(effort_slider(None), "○────○────○────○────○");
        let mut effort = None;
        for expected in ["low", "medium", "high", "xhigh", "max", "max"] {
            step_effort(&mut effort, true);
            assert_eq!(effort.as_deref(), Some(expected));
        }
        for _ in 0..6 {
            step_effort(&mut effort, false);
        }
        assert_eq!(effort, None);
    }

    #[test]
    fn the_checkpoint_editor_changes_models_efforts_and_limits() {
        use KeyCode::{Down, Enter, Esc, Left, Right, Tab};
        let mut panel = panel();
        assert!(matches!(press(&mut panel, &[Down, Down, Enter]), Step::Use(Role::Supervisor)));
        press(&mut panel, &[Tab, Right, Tab, Right, Right, Right]);
        assert_eq!(panel.checkpoint.supervisor.model.as_deref(), Some("zen::gpt-6"));
        assert_eq!(panel.checkpoint.supervisor.effort.as_deref(), Some("high"));
        press(&mut panel, &[Down, Tab, Left]);
        assert_eq!(panel.checkpoint.operator.model.as_deref(), Some("go::deepseek"));
        press(&mut panel, &[Down, Right, Right, Right, Right, Right]);
        assert_eq!(panel.checkpoint.calls_per_check, None);
        assert!(screen(&panel, 120).iter().any(|line| line.contains("◂ [off] ▸ only when the Operator stops")));
        press(&mut panel, &[Right, Left, Left]);
        assert_eq!(panel.checkpoint.calls_per_check, Some(50));
        press(&mut panel, &[Left, Left, Left, Down]);
        assert_eq!((panel.checkpoint.calls_per_check, panel.checkpoint.max_calls), (Some(15), None));
        assert!(screen(&panel, 120).iter().any(|line| line.contains("◂ [unlimited] ▸")));
        press(&mut panel, &[Left, Right, Right]);
        assert_eq!(panel.checkpoint.max_calls, Some(100));
        press(&mut panel, &[Left, Left]);
        assert_eq!(panel.checkpoint.max_calls, None);
        let (row, col) = panel.render(120, 24).1.unwrap();
        press(&mut panel, &[KeyCode::Char('0'), KeyCode::Char('7'), KeyCode::Char('5')]);
        assert_eq!(panel.checkpoint.max_calls, Some(75));
        assert_eq!(panel.render(120, 24).1, Some((row, col + 2)));
        press(&mut panel, &[KeyCode::Backspace, KeyCode::Backspace]);
        assert_eq!(panel.checkpoint.max_calls, None);
        assert!(matches!(panel.key(KeyCode::Char('s'), true), Step::Save));
        assert!(matches!(panel.key(KeyCode::Char('u'), true), Step::Use(Role::Supervisor)));
        // Leaving without saving drops the edits.
        press(&mut panel, &[Esc]);
        assert_eq!(panel.checkpoint, CheckpointConfig::default());
        assert!(matches!(press(&mut panel, &[Esc]), Step::Close));
    }

    #[test]
    fn the_model_list_filters_and_chooses() {
        use KeyCode::{Char, Down, Enter, Tab};
        let mut panel = panel();
        assert_eq!(panel.render(80, 24).1, None);
        press(&mut panel, &[Down, Down, Tab, Down, Enter]);
        press(&mut panel, &[Char('d'), Char('e'), Char('e')]);
        assert_eq!(panel.render(80, 24).1.unwrap().1, 5);
        assert!(screen(&panel, 80).iter().any(|line| line.contains("go:deepseek")));
        press(&mut panel, &[Enter]);
        assert_eq!(panel.render(80, 24).1, None);
        assert_eq!(panel.checkpoint.operator.model.as_deref(), Some("go::deepseek"));
        // A filter without a match changes nothing.
        press(&mut panel, &[Enter, Char('?'), Enter]);
        assert_eq!(panel.checkpoint.operator.model.as_deref(), Some("go::deepseek"));
    }

    #[test]
    fn super_agent_members_use_the_session_provider() {
        use KeyCode::{Down, Right, Tab};
        let mut panel = panel();
        press(&mut panel, &[Down, Tab, Right, Down, Down, Right]);
        assert_eq!(panel.members.coder.model.as_deref(), Some("gpt-6"));
        assert!(!panel.members.tester.enabled);
        assert!(screen(&panel, 100).iter().any(|line| line.contains("◂ [off] ▸")));
    }

    #[test]
    fn rows_fit_narrow_and_wide_terminals() {
        use KeyCode::{Down, Tab};
        let mut panel = panel();
        panel.models = vec!["provider::a-model-with-a-rather-long-identifier-indeed".into()];
        panel.checkpoint.supervisor.model = panel.models.first().cloned();
        for steps in [vec![], vec![Down, Down], vec![Tab]] {
            press(&mut panel, &steps);
            for cols in [60, 80, 160] {
                for line in panel.render(cols, 24).0 {
                    let plain = String::from_utf8(strip_ansi_escapes(&line.0)).unwrap();
                    assert!(UnicodeWidthStr::width(plain.as_str()) < cols, "{cols}: {plain}");
                }
            }
        }
        let wide = screen(&panel, 160);
        assert!(wide.iter().any(|line| line.contains("> Supervisor") && line.contains("◂ [provider:a-model") && line.contains("Effort")));
    }

    fn strip_ansi_escapes(text: &str) -> Vec<u8> {
        let mut plain = Vec::new();
        let mut escape = false;
        for byte in text.bytes() {
            match (escape, byte) {
                (false, 0x1b) => escape = true,
                (false, _) => plain.push(byte),
                (true, b'm') => escape = false,
                (true, _) => {}
            }
        }
        plain
    }

    #[test]
    fn names_are_parsed_as_listed() {
        for role in CHOICES {
            assert_eq!(parse(id(role)).unwrap(), role);
        }
        assert!(parse("router").is_err());
    }
}
