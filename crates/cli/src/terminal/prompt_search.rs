//! Ctrl+R: a panel over the bottom rows that searches earlier prompts.
use super::{
    input::editor::{clipped, TextStyle},
    picker::render_display_line,
};
use chrono::{DateTime, Utc};
use crossterm::{
    cursor::{MoveTo, RestorePosition, SavePosition, Show},
    event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind},
    queue,
    style::Print,
};
use deepseek_code_core::db::session_store::{SearchScope, SentPrompt, Stores};
use std::{
    collections::HashMap,
    io::{self, Write},
    path::PathBuf,
    sync::{mpsc, Mutex},
};
use unicode_width::UnicodeWidthStr;

const LIST_ROWS: usize = 10;
/// Rule, title, filter, blank and key hints around the list.
const FRAME_ROWS: usize = 5;
const AGE_CELLS: usize = 9;

/// The data directory and session whose prompts the panel reads.
static SOURCE: Mutex<Option<(PathBuf, String)>> = Mutex::new(None);
/// The scope chosen last, for the next time the panel opens.
static SCOPE: Mutex<SearchScope> = Mutex::new(SearchScope::Global);

pub(crate) fn set_source(data_dir: PathBuf, session: String) {
    *SOURCE.lock().unwrap_or_else(|error| error.into_inner()) = Some((data_dir, session));
}

enum Loaded {
    Prompts(Vec<SentPrompt>),
    Failed(String),
}

struct Item {
    text: String,
    folded: String,
    at: Option<DateTime<Utc>>,
}

struct Search {
    scope: SearchScope,
    query: String,
    /// Newest first, each text once.
    items: Vec<Item>,
    /// Items that match the query.
    shown: Vec<usize>,
    selected: usize,
    /// The first shown item on the bottom row.
    offset: usize,
    loading: Option<mpsc::Receiver<Loaded>>,
    error: Option<String>,
}

/// Lines sent from this process, slash commands included, which no session
/// stores.
fn sent_here(scope: SearchScope) -> Vec<SentPrompt> {
    let session = crate::terminal::sent_lines();
    crate::terminal::sent_times()
        .into_iter()
        .filter(|(text, _)| scope != SearchScope::Session || session.contains(text))
        .map(|(text, at)| SentPrompt {
            text,
            created_at: at.to_rfc3339(),
        })
        .collect()
}

fn load(scope: SearchScope) -> Option<mpsc::Receiver<Loaded>> {
    let (data_dir, session) = SOURCE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()?;
    let (sender, receiver) = mpsc::channel();
    // Many sessions take seconds to read. A closed panel ends the thread at
    // its next session.
    std::thread::spawn(move || {
        let result = Stores::open(&data_dir)
            .and_then(|stores| stores.open_session(&session))
            .and_then(|session| {
                session.sent_prompts(scope, &mut |prompts| {
                    sender.send(Loaded::Prompts(prompts)).is_ok()
                })
            });
        if let Err(error) = result {
            let _ = sender.send(Loaded::Failed(format!("{error:#}")));
        }
    });
    Some(receiver)
}

fn fold(text: &str) -> String {
    text.to_lowercase()
}

/// `5m ago`, short enough for a column.
fn age(at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    let Some(at) = at else {
        return String::new();
    };
    match (now - at).num_seconds().max(0) {
        0..=59 => "just now".to_owned(),
        seconds @ 60..=3599 => format!("{}m ago", seconds / 60),
        seconds @ 3600..=86_399 => format!("{}h ago", seconds / 3600),
        seconds => format!("{}d ago", seconds / 86_400),
    }
}

/// Clips to the width with an ellipsis and fills it with spaces.
fn cell(text: &str, width: usize) -> String {
    let mut shown = clipped(text, width);
    if shown.width() < clipped(text, usize::MAX).width() && width > 1 {
        shown = format!("{}…", clipped(text, width - 1));
    }
    let fill = width.saturating_sub(shown.width());
    shown + &" ".repeat(fill)
}

fn paint(text: String, tone: TextStyle, color: bool) -> String {
    render_display_line(&(text, tone), color)
}

impl Search {
    fn new(scope: SearchScope) -> Self {
        let mut search = Self {
            scope,
            query: String::new(),
            items: Vec::new(),
            shown: Vec::new(),
            selected: 0,
            offset: 0,
            loading: None,
            error: None,
        };
        search.add(sent_here(scope));
        search
    }

    fn change_scope(&mut self) {
        let scope = match self.scope {
            SearchScope::Global => SearchScope::Session,
            SearchScope::Session => SearchScope::Project,
            SearchScope::Project => SearchScope::Global,
        };
        *SCOPE.lock().unwrap_or_else(|error| error.into_inner()) = scope;
        let query = std::mem::take(&mut self.query);
        *self = Self::new(scope);
        self.query = query;
        self.filter(None);
        self.loading = load(scope);
    }

    /// Merges prompts and keeps the selected one selected, except that a panel
    /// still at the newest prompt stays there.
    fn add(&mut self, prompts: Vec<SentPrompt>) {
        let keep = (self.selected > 0)
            .then(|| self.current().map(str::to_owned))
            .flatten();
        let mut known: HashMap<String, usize> = self
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| (item.text.clone(), index))
            .collect();
        for prompt in prompts {
            let text = prompt.text.trim_end().to_owned();
            if text.trim().is_empty() {
                continue;
            }
            let at = DateTime::parse_from_rfc3339(&prompt.created_at)
                .ok()
                .map(|time| time.with_timezone(&Utc));
            if let Some(&index) = known.get(&text) {
                self.items[index].at = self.items[index].at.max(at);
            } else {
                known.insert(text.clone(), self.items.len());
                self.items.push(Item {
                    folded: fold(&text),
                    text,
                    at,
                });
            }
        }
        self.items.sort_by_key(|item| std::cmp::Reverse(item.at));
        self.filter(keep.as_deref());
    }

    fn filter(&mut self, keep: Option<&str>) {
        let query = fold(&self.query);
        let words: Vec<_> = query.split_whitespace().collect();
        self.shown = (0..self.items.len())
            .filter(|&index| {
                words
                    .iter()
                    .all(|word| self.items[index].folded.contains(word))
            })
            .collect();
        self.selected = keep
            .and_then(|text| {
                self.shown
                    .iter()
                    .position(|&index| self.items[index].text == text)
            })
            .unwrap_or(0);
    }

    fn current(&self) -> Option<&str> {
        self.shown
            .get(self.selected)
            .map(|&index| self.items[index].text.as_str())
    }

    /// Takes what the loader has sent; returns whether anything changed.
    fn receive(&mut self) -> bool {
        let Some(receiver) = &self.loading else {
            return false;
        };
        let mut prompts = Vec::new();
        let mut done = false;
        loop {
            match receiver.try_recv() {
                Ok(Loaded::Prompts(more)) => prompts.extend(more),
                Ok(Loaded::Failed(error)) => self.error = Some(error),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        if done {
            self.loading = None;
        }
        let changed = done || !prompts.is_empty();
        if !prompts.is_empty() {
            self.add(prompts);
        }
        changed
    }

    fn older(&mut self, count: usize) {
        self.selected = (self.selected + count).min(self.shown.len().saturating_sub(1));
    }

    /// The panel's rows and the cursor cell in the filter row.
    fn render(
        &mut self,
        width: usize,
        height: usize,
        now: DateTime<Utc>,
        color: bool,
    ) -> (Vec<String>, usize, usize) {
        let list = LIST_ROWS.min(height.saturating_sub(FRAME_ROWS)).max(1);
        // The outermost rows count what does not fit, but a very short panel
        // has only room for prompts.
        let counts = list >= 4;
        self.offset = self.offset.min(self.selected);
        let (mut below, mut above, mut room);
        loop {
            below = counts && self.offset > 0;
            room = list - usize::from(below);
            above = counts && self.shown.len() - self.offset.min(self.shown.len()) > room;
            room -= usize::from(above);
            if self.selected < self.offset + room {
                break;
            }
            self.offset += 1;
        }
        let left = if width >= 100 {
            width * 52 / 100
        } else {
            width
        };
        let mut rows = Vec::new();
        if above {
            let count = self.shown.len() - self.offset - room;
            rows.push(paint(
                cell(&format!("    ↑ {count} more"), left),
                TextStyle::Muted,
                color,
            ));
        }
        let end = (self.offset + room).min(self.shown.len());
        for index in (self.offset..end).rev() {
            let item = &self.items[self.shown[index]];
            let line = item.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let when = cell(&age(item.at, now), AGE_CELLS);
            let body = cell(&line, left.saturating_sub(AGE_CELLS + 6));
            rows.push(if index == self.selected {
                paint(format!("  ❯ {when}{body}  "), TextStyle::Selected, color)
            } else {
                format!("    {}{body}  ", paint(when, TextStyle::Muted, color))
            });
        }
        if below {
            let text = format!("    ↓ {} more", self.offset);
            rows.push(paint(cell(&text, left), TextStyle::Muted, color));
        }
        if self.shown.is_empty() {
            let text = match (&self.error, self.loading.is_some()) {
                (Some(error), _) => format!("    Cannot read earlier prompts: {error}"),
                (None, true) => "    Loading…".to_owned(),
                (None, false) => "    No matching prompts".to_owned(),
            };
            rows.push(paint(cell(&text, left), TextStyle::Muted, color));
        }
        while rows.len() < list {
            rows.insert(0, " ".repeat(left));
        }
        if left < width && list >= 3 {
            let inner = width - left - 4;
            let mut lines = self
                .current()
                .map(|text| super::input::editor::wrap_detail(text, inner))
                .unwrap_or_default();
            if lines.len() > list - 2 {
                let hidden = lines.len() - (list - 3);
                lines.truncate(list - 3);
                lines.push(format!("… {hidden} more lines"));
            }
            lines.resize(list - 2, String::new());
            let edge = |text: String| paint(text, TextStyle::Border, color);
            let side = edge("│".into());
            for (row, line) in rows.iter_mut().zip(
                std::iter::once(edge(format!("╭{}╮", "─".repeat(inner + 2))))
                    .chain(
                        lines
                            .iter()
                            .map(|line| format!("{side} {} {side}", cell(line, inner))),
                    )
                    .chain([edge(format!("╰{}╯", "─".repeat(inner + 2)))]),
            ) {
                row.push_str(&line);
            }
        }
        let scope = match self.scope {
            SearchScope::Session => "this session",
            SearchScope::Project => "this project",
            SearchScope::Global => "everywhere",
        };
        let mut title = format!("  Search prompts · {scope}");
        if self.loading.is_some() {
            title.push_str(" · loading…");
        } else if self.error.is_some() && !self.shown.is_empty() {
            title.push_str(" · some prompts could not be read");
        }
        let mut panel = vec![
            paint("─".repeat(width), TextStyle::Border, color),
            paint(clipped(&title, width), TextStyle::Accent, color),
        ];
        panel.append(&mut rows);
        // Keep the end of a long filter, where typing happens, in view.
        let mut query = self.query.as_str();
        while query.width() > width.saturating_sub(5) {
            query = &query[query.chars().next().map_or(0, char::len_utf8)..];
        }
        let filter = panel.len();
        panel.push(if query.is_empty() {
            format!(
                "  ⌕ {}",
                paint("Filter history…".into(), TextStyle::Muted, color)
            )
        } else {
            format!("  ⌕ {query}")
        });
        panel.push(String::new());
        panel.push(paint(
            clipped(
                "  ↑/↓ to navigate · ctrl+s to change scope · enter to use · esc to cancel",
                width,
            ),
            TextStyle::Muted,
            color,
        ));
        (panel, filter, 4 + query.width())
    }

    /// `Some` closes the panel, with the chosen prompt if there is one.
    fn key(&mut self, key: KeyEvent) -> Option<Option<String>> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match (key.code, control) {
            (KeyCode::Esc, _) | (KeyCode::Char('c'), true) => return Some(None),
            (KeyCode::Enter | KeyCode::Tab, _) => {
                return self.current().map(|text| Some(text.to_owned()))
            }
            (KeyCode::Up, _) | (KeyCode::Char('r' | 'p'), true) => self.older(1),
            (KeyCode::Down, _) | (KeyCode::Char('n'), true) => {
                self.selected = self.selected.saturating_sub(1)
            }
            (KeyCode::PageUp, _) => self.older(LIST_ROWS - 2),
            (KeyCode::PageDown, _) => self.selected = self.selected.saturating_sub(LIST_ROWS - 2),
            (KeyCode::Char('s'), true) => self.change_scope(),
            (KeyCode::Char('u'), true) => {
                self.query.clear();
                self.filter(None);
            }
            (KeyCode::Backspace, _) => {
                self.query.pop();
                self.filter(None);
            }
            (KeyCode::Char(ch), false) if !key.modifiers.contains(KeyModifiers::ALT) => {
                self.query.push(ch);
                self.filter(None);
            }
            _ => {}
        }
        None
    }
}

/// Shows the panel over `background` and puts those rows back afterwards.
/// Returns the prompt to put in the input.
pub(crate) fn show(
    background: &[String],
    next: &mut dyn FnMut() -> io::Result<Option<Event>>,
) -> io::Result<Option<String>> {
    let scope = *SCOPE.lock().unwrap_or_else(|error| error.into_inner());
    let mut search = Search::new(scope);
    search.loading = load(scope);
    run(
        &mut search,
        background,
        next,
        &mut crate::terminal_output::stderr(),
    )
}

fn run(
    search: &mut Search,
    background: &[String],
    next: &mut dyn FnMut() -> io::Result<Option<Event>>,
    out: &mut impl Write,
) -> io::Result<Option<String>> {
    let color = std::env::var_os("NO_COLOR").is_none();
    let mut touched = usize::MAX;
    queue!(out, SavePosition)?;
    let result = (|| loop {
        let (columns, height) = crate::terminal::size();
        let height = (height as usize).max(1);
        let width = (columns as usize).saturating_sub(1).max(8);
        let (mut rows, mut filter, column) = search.render(width, height, Utc::now(), color);
        // A tiny terminal keeps the rows around the filter.
        let hidden = rows.len().saturating_sub(height);
        rows.drain(..hidden);
        filter = filter.saturating_sub(hidden);
        let top = height - rows.len();
        touched = touched.min(top);
        queue!(out, Print("\x1b[?2026h"))?;
        for (index, row) in rows.iter().enumerate() {
            queue!(
                out,
                MoveTo(0, (top + index) as u16),
                Print("\x1b[0m\x1b[2K"),
                Print(row)
            )?;
        }
        queue!(
            out,
            MoveTo(column as u16, (top + filter) as u16),
            Show,
            Print("\x1b[?2026l")
        )?;
        out.flush()?;
        loop {
            let event = next()?;
            let changed = search.receive();
            match event {
                Some(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                    if let Some(choice) = search.key(key) {
                        return Ok(choice);
                    }
                }
                Some(Event::Paste(text)) => {
                    search
                        .query
                        .push_str(&text.split_whitespace().collect::<Vec<_>>().join(" "));
                    search.filter(None);
                }
                Some(Event::Mouse(mouse)) => match mouse.kind {
                    MouseEventKind::ScrollUp => search.older(1),
                    MouseEventKind::ScrollDown => {
                        search.selected = search.selected.saturating_sub(1)
                    }
                    _ if changed => {}
                    _ => continue,
                },
                Some(Event::Resize(..)) => {}
                _ if changed => {}
                _ => continue,
            }
            break;
        }
    })();
    for row in touched..crate::terminal::size().1 as usize {
        queue!(
            out,
            MoveTo(0, row as u16),
            Print("\x1b[0m\x1b[2K"),
            Print(background.get(row).map(String::as_str).unwrap_or_default())
        )?;
    }
    queue!(out, RestorePosition)?;
    out.flush()?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(text: &str, minutes: i64) -> SentPrompt {
        SentPrompt {
            text: text.into(),
            created_at: (now() - chrono::Duration::minutes(minutes)).to_rfc3339(),
        }
    }
    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }
    fn search(prompts: Vec<SentPrompt>) -> Search {
        let mut search = Search::new(SearchScope::Global);
        search.items.clear();
        search.add(prompts);
        search
    }
    fn press(
        search: &mut Search,
        code: KeyCode,
        modifiers: KeyModifiers,
    ) -> Option<Option<String>> {
        search.key(KeyEvent::new(code, modifiers))
    }

    #[test]
    fn the_newest_prompt_is_at_the_bottom_with_its_full_text_beside_it() {
        let mut prompts: Vec<_> = (2..30)
            .map(|n| prompt(&format!("older {n}"), n * 60))
            .collect();
        prompts.push(prompt("第一行\n第二行", 7));
        let mut search = search(prompts);
        let (rows, filter, column) = search.render(120, 40, now(), false);
        assert_eq!(rows.len(), LIST_ROWS + FRAME_ROWS);
        assert_eq!(rows[1], "  Search prompts · everywhere");
        assert!(
            rows[2].starts_with("    ↑ 20 more") && rows[2].ends_with('╮'),
            "{}",
            rows[2]
        );
        assert!(rows[3].contains("│ 第一行") && rows[4].contains("│ 第二行"));
        assert!(
            rows[11].starts_with("  ❯ 7m ago   第一行 第二行"),
            "{}",
            rows[11]
        );
        assert!(
            rows[10].starts_with("    2h ago   older 2 "),
            "{}",
            rows[10]
        );
        assert_eq!((rows[filter].as_str(), column), ("  ⌕ Filter history…", 4));
        for row in &rows[2..12] {
            assert_eq!(row.width(), 120, "{row}");
        }
        // No room for the text beside a narrow list.
        let (rows, ..) = search.render(60, 40, now(), false);
        assert!(rows
            .iter()
            .all(|row| row.width() <= 60 && !row.contains('│')));
    }

    #[test]
    fn navigation_scrolls_and_the_selection_is_always_visible() {
        for height in [3, 7, 9, 12, 40] {
            let mut search = search((0..50).map(|n| prompt(&format!("p{n:02}"), n)).collect());
            let check = |search: &mut Search| {
                let text = search.current().unwrap().to_owned();
                let (rows, ..) = search.render(80, height, now(), false);
                let marked = rows
                    .iter()
                    .filter(|row| row.contains('❯'))
                    .collect::<Vec<_>>();
                assert!(
                    marked.len() == 1 && marked[0].contains(&text),
                    "{height}: {rows:?}"
                );
            };
            for _ in 0..55 {
                check(&mut search);
                press(&mut search, KeyCode::Up, KeyModifiers::NONE);
            }
            assert_eq!(search.current(), Some("p49"));
            for _ in 0..55 {
                check(&mut search);
                press(&mut search, KeyCode::Down, KeyModifiers::NONE);
            }
            assert_eq!(search.current(), Some("p00"));
        }
    }

    #[test]
    fn typing_filters_by_every_word_and_enter_returns_the_whole_prompt() {
        let mut search = search(vec![
            prompt("Fix the Bash\noutput", 5),
            prompt("fix the docs", 4),
            prompt("fix the docs", 90),
        ]);
        assert_eq!(search.items.len(), 2);
        assert_eq!(age(search.items[0].at, now()), "4m ago");
        for ch in "BASH fix".chars() {
            assert!(press(&mut search, KeyCode::Char(ch), KeyModifiers::NONE).is_none());
        }
        assert_eq!(search.shown.len(), 1);
        let chosen = press(&mut search, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(chosen, Some(Some("Fix the Bash\noutput".into())));
        press(&mut search, KeyCode::Char('z'), KeyModifiers::NONE);
        // Nothing to use: the panel stays, and Esc leaves without a prompt.
        assert_eq!(press(&mut search, KeyCode::Enter, KeyModifiers::NONE), None);
        assert_eq!(
            press(&mut search, KeyCode::Esc, KeyModifiers::NONE),
            Some(None)
        );
        press(&mut search, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(search.shown.len(), 2);
    }

    #[test]
    fn prompts_that_arrive_later_do_not_move_the_selection() {
        let mut search = search(vec![prompt("a", 10), prompt("b", 20)]);
        search.add(vec![prompt("newest", 1)]);
        assert_eq!(search.current(), Some("newest"));
        search.older(2);
        assert_eq!(search.current(), Some("b"));
        search.add(vec![prompt("between", 15), prompt("old", 99)]);
        assert_eq!(search.current(), Some("b"));
    }

    #[test]
    fn closing_puts_the_covered_rows_back() {
        let background = vec!["COVERED".to_owned(); 300];
        let mut out = Vec::new();
        let mut search = search(vec![prompt("one", 1)]);
        let mut next = || {
            Ok(Some(Event::Key(KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            ))))
        };
        assert_eq!(
            run(&mut search, &background, &mut next, &mut out).unwrap(),
            None
        );
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("Search prompts") && out.contains("COVERED"));
        assert!(!out.contains("1049") && out.ends_with("\x1b8"));
    }
}
