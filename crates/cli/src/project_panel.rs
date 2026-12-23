//! `/project` shows saved roots, not just those admitted to this session.
use crate::alias_panel::Field;
use crate::provider_panel::search_box_lines;
use crate::terminal::input::editor::{clipped, wrap_detail, DisplayLine, TextStyle};
use crate::terminal::panel::PanelScreen;
use crate::terminal::paste_input::Reader;
use anyhow::{ensure, Context, Result};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use deepseek_code_core::db::{
    project_repo,
    session_store::{DirectoryEdit, ProjectDirectories, SessionDb},
};
use std::{path::Path, time::Duration};
use unicode_width::UnicodeWidthStr;

const TABS: [&str; 4] = ["Overview", "Directories", "Session", "Instructions"];

enum View {
    List,
    Add(Field),
    Confirm(DirectoryEdit, String),
}

struct Panel<'a> {
    session: &'a SessionDb,
    cwd: &'a Path,
    saved: ProjectDirectories,
    tab: usize,
    selected: usize,
    view: View,
    notice: String,
}

impl<'a> Panel<'a> {
    fn new(session: &'a SessionDb, cwd: &'a Path) -> Result<Self> {
        Ok(Self {
            session,
            cwd,
            saved: session.project_directories()?,
            tab: 0,
            selected: 0,
            view: View::List,
            notice: String::new(),
        })
    }

    fn rows(&self) -> Vec<String> {
        let p = &self.saved.project;
        match self.tab {
            0 => vec![
                format!("Name          {}", p.name),
                format!("ID            {}", p.id),
                format!("Workspace     {}", self.cwd.display()),
                format!(
                    "Directories   {} project, {} session",
                    p.folders.len(),
                    self.saved.session.len()
                ),
                format!(
                    "Missing       {}",
                    p.folders
                        .iter()
                        .filter(|f| !Path::new(&f.path).is_dir())
                        .count()
                ),
            ],
            1 | 2 => {
                let mut rows = Vec::new();
                for (i, f) in p.folders.iter().enumerate() {
                    let excluded = self.saved.excluded.contains(&f.path);
                    if self.tab == 2 && excluded {
                        continue;
                    }
                    let label = if i == 0 {
                        "Primary"
                    } else if !Path::new(&f.path).is_dir() {
                        "Missing"
                    } else if excluded {
                        "Excluded"
                    } else if !f.trusted {
                        "Untrusted"
                    } else {
                        "Project"
                    };
                    rows.push(format!("[{label}] {}", f.path));
                }
                if self.tab == 2 {
                    rows.extend(
                        self.saved
                            .session
                            .iter()
                            .map(|path| format!("[Session] {path}")),
                    );
                }
                rows
            }
            _ => p
                .instructions
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("No saved project instructions.")
                .lines()
                .map(String::from)
                .collect(),
        }
    }

    fn render(&self, cols: usize, height: usize) -> (Vec<DisplayLine>, Option<(usize, usize)>) {
        use TextStyle::*;
        let w = cols.saturating_sub(1).max(6);
        let tabs = TABS
            .iter()
            .enumerate()
            .map(|(i, name)| {
                if i == self.tab {
                    format!("[{name}]")
                } else {
                    name.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("  ");
        let mut lines = vec![
            ("─".repeat(w), Border),
            (
                if tabs.width() <= w {
                    tabs
                } else {
                    clipped(&format!("[{}]  Tab →", TABS[self.tab]), w)
                },
                Accent,
            ),
        ];
        let mut cursor = None;
        let footer = match &self.view {
            View::List => {
                let rows = self.rows();
                let room = height.saturating_sub(6).max(1);
                let start = (self.selected + 1).saturating_sub(room);
                for (i, row) in rows.iter().enumerate().skip(start).take(room) {
                    let active = self.selected == i && matches!(self.tab, 1 | 2);
                    let prefix = if active { "> " } else { "  " };
                    lines.push((
                        clipped(&format!("{prefix}{}", clean(row)), w),
                        if active { Selected } else { Plain },
                    ));
                }
                if matches!(self.tab, 1 | 2) {
                    "↑↓ select · A add · D remove · R refresh · Tab switch · Esc close"
                } else {
                    "Tab switch · R refresh · Esc close"
                }
            }
            View::Add(field) => {
                lines.push((
                    clipped("Directory path (absolute or relative to workspace)", w),
                    Plain,
                ));
                let prefix: String = field.chars[..field.cursor].iter().collect();
                let mut visible = prefix.as_str();
                while visible.width() > w.saturating_sub(4) {
                    visible = &visible[visible.chars().next().unwrap().len_utf8()..];
                }
                let text = format!(
                    "{visible}{}",
                    field.chars[field.cursor..].iter().collect::<String>()
                );
                let (input, row, _) = search_box_lines(&text, w);
                cursor = Some((lines.len() + row, 2 + visible.width()));
                lines.extend(input);
                "Enter review · Esc cancel"
            }
            View::Confirm(edit, path) => {
                let question = match edit {
                    DirectoryEdit::TrustProject => {
                        "Add and trust this directory for all project sessions?"
                    }
                    DirectoryEdit::AddSession => {
                        "Add and trust this directory for this session only?"
                    }
                    DirectoryEdit::RemoveProject => {
                        "Remove project binding? Files on disk will not be deleted."
                    }
                    DirectoryEdit::RemoveSession => {
                        "Remove session binding? Files on disk will not be deleted."
                    }
                };
                lines.extend(wrap_detail(question, w).into_iter().map(|s| (s, Accent)));
                lines.extend(wrap_detail(&clean(path), w).into_iter().map(|s| (s, Plain)));
                "Enter confirm · Esc cancel"
            }
        };
        if !self.notice.is_empty() {
            lines.push((clipped(&clean(&self.notice), w), Accent));
        }
        lines.push((String::new(), Plain));
        lines.push((clipped(footer, w), Muted));
        (lines, cursor)
    }

    fn key(&mut self, key: KeyEvent) -> Result<bool> {
        self.notice.clear();
        match &mut self.view {
            View::Add(field) => match key.code {
                KeyCode::Esc => self.view = View::List,
                KeyCode::Enter => {
                    let raw = field.text();
                    let raw = raw.trim().trim_matches('"');
                    ensure!(!raw.is_empty(), "Enter a directory");
                    let target = self.cwd.join(raw);
                    let path = project_repo::normalize_folders(&[target
                        .to_str()
                        .context("Invalid path")?
                        .to_owned()])?
                    .remove(0);
                    let edit = if self.tab == 1 {
                        DirectoryEdit::TrustProject
                    } else {
                        DirectoryEdit::AddSession
                    };
                    self.view = View::Confirm(edit, path);
                }
                _ => field.key(key),
            },
            View::Confirm(edit, path) => match key.code {
                KeyCode::Esc => self.view = View::List,
                KeyCode::Enter => {
                    let result = self
                        .session
                        .edit_directory(&self.saved.project, *edit, path);
                    self.view = View::List;
                    self.reload()?;
                    result?;
                    self.notice = "Directory settings updated".into();
                }
                _ => {}
            },
            View::List => match key.code {
                KeyCode::Esc => return Ok(false),
                KeyCode::Tab | KeyCode::Right | KeyCode::BackTab | KeyCode::Left => {
                    let step = if matches!(key.code, KeyCode::Left | KeyCode::BackTab) {
                        TABS.len() - 1
                    } else {
                        1
                    };
                    self.tab = (self.tab + step) % TABS.len();
                    self.selected = 0;
                }
                KeyCode::Down => {
                    self.selected = (self.selected + 1).min(self.rows().len().saturating_sub(1))
                }
                KeyCode::Up => self.selected = self.selected.saturating_sub(1),
                KeyCode::Char('r' | 'R') => self.reload()?,
                KeyCode::Char('a' | 'A') if matches!(self.tab, 1 | 2) => {
                    self.view = View::Add(Field::default())
                }
                KeyCode::Char('d' | 'D') | KeyCode::Delete if self.tab == 1 => {
                    ensure!(self.selected != 0, "Cannot remove the primary directory");
                    self.view = View::Confirm(
                        DirectoryEdit::RemoveProject,
                        self.saved.project.folders[self.selected].path.clone(),
                    );
                }
                KeyCode::Char('d' | 'D') | KeyCode::Delete if self.tab == 2 => {
                    let inherited = self.rows().len() - self.saved.session.len();
                    ensure!(
                        self.selected >= inherited,
                        "Manage project directories on the Directories tab"
                    );
                    self.view = View::Confirm(
                        DirectoryEdit::RemoveSession,
                        self.saved.session[self.selected - inherited].clone(),
                    );
                }
                _ => {}
            },
        }
        Ok(true)
    }

    fn reload(&mut self) -> Result<()> {
        self.saved = self.session.project_directories()?;
        self.selected = self.selected.min(self.rows().len().saturating_sub(1));
        Ok(())
    }
}

fn clean(text: &str) -> String {
    let mut display = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            display.extend(ch.escape_default());
        } else {
            display.push(ch);
        }
    }
    display
}

pub(crate) fn run(session: &SessionDb, cwd: &Path) -> Result<()> {
    let mut panel = Panel::new(session, cwd)?;
    if !crate::terminal::picker::available() {
        for (i, tab) in TABS.iter().enumerate() {
            panel.tab = i;
            command_eprintln!(
                "{tab}\n{}",
                panel
                    .rows()
                    .iter()
                    .map(|s| clean(s))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
        return Ok(());
    }
    let mut screen = PanelScreen::enter()?;
    let mut reader = Reader::new()?;
    loop {
        let (cols, rows) = crate::terminal::size();
        let (lines, cursor) = panel.render(cols as usize, rows as usize);
        screen.frame.draw(&lines, cursor)?;
        match reader.next(Duration::from_millis(200))? {
            Some(Event::Resize(_, rows)) => screen.frame.resized(rows)?,
            Some(Event::Paste(text)) => {
                if let View::Add(field) = &mut panel.view {
                    field.insert(&text.replace(char::is_control, ""));
                }
            }
            Some(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    return Ok(());
                }
                match panel.key(key) {
                    Ok(false) => return Ok(()),
                    Err(e) => panel.notice = format!("{e:#}"),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepseek_code_core::db::session_store::Stores;

    #[test]
    fn project_panel_requires_confirmation_and_separates_scopes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let cwd = root.path().join("main");
        std::fs::create_dir(&cwd)?;
        let extra = cwd.join("extra");
        std::fs::create_dir(&extra)?;
        let stores = Stores::open(&root.path().join("data"))?;
        let db = stores.create_code_session(&cwd, "m", "p", &uuid::Uuid::new_v4().to_string())?;
        let mut panel = Panel::new(&db, &cwd)?;
        let (lines, cursor) = panel.render(120, 24);
        assert_eq!(cursor, None);
        assert_eq!(lines[1].0, "[Overview]  Directories  Session  Instructions");
        assert!(lines[2].0.starts_with("  Name"));
        assert!(lines[lines.len() - 3].0.starts_with("  Missing"));
        assert!(lines[lines.len() - 2].0.is_empty());
        assert_eq!(
            lines.last().unwrap().0,
            "Tab switch · R refresh · Esc close"
        );
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        use KeyCode::*;
        panel.key(key(Tab))?;
        assert_eq!(panel.render(120, 24).1, None);
        assert!(panel.key(key(Char('d'))).is_err());
        panel.key(key(Char('a')))?;
        let (row, col) = panel.render(120, 24).1.unwrap();
        assert_eq!(col, 2);
        for c in "extra".chars() {
            panel.key(key(Char(c)))?;
        }
        assert_eq!(panel.render(120, 24).1, Some((row, col + 5)));
        panel.key(key(Enter))?;
        assert_eq!(panel.render(120, 24).1, None);
        assert_eq!(db.project_directories()?.project.folders.len(), 1);
        panel.key(key(Enter))?;
        panel.key(key(Down))?;
        panel.key(key(Char('d')))?;
        assert!(panel
            .render(40, 20)
            .0
            .iter()
            .all(|(line, _)| line.width() < 40));
        panel.key(key(Esc))?;
        panel.key(key(Tab))?;
        panel.key(key(Down))?;
        assert!(panel.key(key(Char('d'))).is_err());
        assert_eq!(db.project_directories()?.project.folders.len(), 2);
        assert!(extra.is_dir());
        Ok(())
    }
}
