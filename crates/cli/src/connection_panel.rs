//! `/db-config` and `/ssh-config`: saved connections, laid out like `/provider`.
//! Everything stays in this panel; the model never sees what is typed here.
use crate::alias_panel::Field;
use crate::provider_panel::search_box_lines;
use crate::terminal::input::editor::{clipped, DisplayLine, TextStyle};
use crate::terminal::panel::PanelScreen;
use crate::terminal::paste_input::Reader;
use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use deepseek_code_core::tools::connections::{self, Saved, ENGINES, SSH};
use std::path::{Path, PathBuf};
use std::time::Duration;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const LABEL_WIDTH: usize = 13;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Kind,
    Name,
    Host,
    Port,
    Username,
    Password,
    Target,
}

fn parts(kind: &str) -> &'static [Part] {
    use Part::*;
    match kind {
        SSH => &[Name, Host, Port, Username, Password, Target],
        "sqlite" => &[Kind, Name, Target],
        _ => &[Kind, Name, Host, Port, Username, Password, Target],
    }
}

fn label(part: Part, kind: &str) -> &'static str {
    match (part, kind) {
        (Part::Kind, _) => "type",
        (Part::Name, _) => "name",
        (Part::Host, _) => "host",
        (Part::Port, _) => "port",
        (Part::Username, _) => "username",
        (Part::Password, _) => "password",
        (Part::Target, SSH) => "key file",
        (Part::Target, "sqlite") => "file",
        (Part::Target, _) => "database",
    }
}

/// What an empty field means, shown in its place.
fn placeholder(part: Part, kind: &str) -> &'static str {
    match (part, kind) {
        (Part::Port, SSH) => "22, or as in ~/.ssh/config",
        (Part::Port, "postgres") => "5432",
        (Part::Port, _) => "3306",
        (Part::Password, SSH) => "none: log in with a key",
        (Part::Password, _) => "none",
        (Part::Target, SSH) => "default key",
        (Part::Target, "mysql" | "postgres") => "none",
        _ => "",
    }
}

struct Form {
    previous: Option<String>,
    kind: String,
    /// In the order of the `Part`s after `Kind`.
    fields: [Field; 6],
    selected: usize,
    error: Option<String>,
}

impl Form {
    fn new(previous: Option<&Saved>, ssh: bool) -> Self {
        let blank = Saved {
            kind: if ssh { SSH } else { ENGINES[0] }.into(),
            ..Default::default()
        };
        let saved = previous.unwrap_or(&blank);
        Self {
            previous: previous.map(|saved| saved.name.clone()),
            kind: saved.kind.clone(),
            fields: [
                &saved.name,
                &saved.host,
                &saved.port,
                &saved.username,
                &saved.password,
                &saved.target,
            ]
            .map(|text| Field::new(text)),
            selected: 0,
            error: None,
        }
    }

    fn part(&self) -> Part {
        parts(&self.kind)[self.selected]
    }

    fn field(&mut self) -> Option<&mut Field> {
        match self.part() {
            Part::Kind => None,
            part => Some(&mut self.fields[part as usize - 1]),
        }
    }

    fn saved(&self) -> Saved {
        // A field the type has no use for may still hold text from another one.
        let text = |part: Part| {
            let used = parts(&self.kind).contains(&part);
            used.then(|| self.fields[part as usize - 1].text())
                .unwrap_or_default()
        };
        Saved {
            kind: self.kind.clone(),
            name: text(Part::Name),
            host: text(Part::Host),
            port: text(Part::Port),
            username: text(Part::Username),
            password: text(Part::Password),
            target: text(Part::Target),
        }
    }

    fn step_kind(&mut self, delta: usize) {
        let at = ENGINES
            .iter()
            .position(|kind| *kind == self.kind)
            .unwrap_or(0);
        self.kind = ENGINES[(at + delta) % ENGINES.len()].into();
    }
}

enum View {
    List,
    Form(Form),
    Delete(Saved),
}

struct Panel {
    data_dir: PathBuf,
    workspace: PathBuf,
    ssh: bool,
    rows: Vec<Saved>,
    filter: String,
    selected: usize,
    notice: Option<(String, TextStyle)>,
    view: View,
}

/// Where a connection leads, without its password.
fn address(saved: &Saved) -> String {
    if saved.kind == "sqlite" {
        return saved.target.clone();
    }
    let mut text = saved.host.clone();
    if !saved.username.is_empty() {
        text = format!("{}@{text}", saved.username);
    }
    if !saved.port.is_empty() {
        text = format!("{text}:{}", saved.port);
    }
    if saved.kind == SSH {
        let login = if saved.password.is_empty() {
            "key"
        } else {
            "password"
        };
        return format!("{text} \u{b7} {login}");
    }
    if !saved.target.is_empty() {
        text = format!("{text}/{}", saved.target);
    }
    text
}

fn detail(saved: &Saved) -> String {
    if saved.kind == SSH {
        address(saved)
    } else {
        format!("{:<8}  {}", saved.kind, address(saved))
    }
}

impl Panel {
    fn load(data_dir: &Path, workspace: &Path, ssh: bool) -> Result<Self> {
        Ok(Self {
            rows: connections::list(data_dir, ssh)?,
            data_dir: data_dir.into(),
            workspace: workspace.into(),
            ssh,
            filter: String::new(),
            selected: 0,
            notice: None,
            view: View::List,
        })
    }

    fn visible(&self) -> Vec<&Saved> {
        let filter = self.filter.to_lowercase();
        let matches = |saved: &&Saved| {
            format!("{} {}", saved.name, detail(saved))
                .to_lowercase()
                .contains(&filter)
        };
        self.rows.iter().filter(matches).collect()
    }

    fn render(&self, cols: usize, rows: usize) -> (Vec<DisplayLine>, usize, usize) {
        let width = cols.saturating_sub(1).max(40);
        let title = if self.ssh {
            "SSH connections"
        } else {
            "Database connections"
        };
        let mut lines = vec![
            ("\u{2500}".repeat(width), TextStyle::Border),
            (format!("  {title}"), TextStyle::Plain),
        ];
        match &self.view {
            View::List => self.render_list(lines, width, rows.max(12)),
            View::Form(form) => render_form(form, lines, width),
            View::Delete(saved) => {
                lines.push((String::new(), TextStyle::Plain));
                let question = format!("  Delete connection {}?", saved.name);
                lines.push((clipped(&question, width), TextStyle::Accent));
                lines.push((String::new(), TextStyle::Plain));
                let hint = "  [ enter confirm delete ] \u{b7} [ esc cancel ]";
                lines.push((clipped(hint, width), TextStyle::Muted));
                (lines, 3, 2)
            }
        }
    }

    fn render_list(
        &self,
        mut lines: Vec<DisplayLine>,
        width: usize,
        height: usize,
    ) -> (Vec<DisplayLine>, usize, usize) {
        let (search, row, cursor_col) = search_box_lines(&self.filter, width);
        let cursor_row = lines.len() + row;
        lines.extend(search);
        let visible = self.visible();
        let selected = self.selected.min(visible.len().saturating_sub(1));
        let room = height
            .saturating_sub(lines.len() + 3 + usize::from(self.notice.is_some()))
            .max(1);
        let start = (selected + 1).saturating_sub(room);
        let end = (start + room).min(visible.len());
        let more = format!("  \u{2191}{start} \u{2193}{}", visible.len() - end);
        lines.push((more, TextStyle::Muted));
        if visible.is_empty() {
            let text = if self.rows.is_empty() {
                "  No saved connections. Press ^a to add one."
            } else {
                "  No matching connections"
            };
            lines.push((clipped(text, width), TextStyle::Muted));
        }
        let column = visible.iter().map(|saved| saved.name.width()).max();
        for (index, saved) in visible.iter().enumerate().take(end).skip(start) {
            let padding = " ".repeat(column.unwrap_or(0) - saved.name.width());
            let (marker, style) = if index == selected {
                (">", TextStyle::Selected)
            } else {
                (" ", TextStyle::Plain)
            };
            let text = format!("{marker} {}{padding}   {}", saved.name, detail(saved));
            lines.push((clipped(&text, width), style));
        }
        lines.push((String::new(), TextStyle::Plain));
        if let Some((notice, style)) = &self.notice {
            lines.push((clipped(&format!("  {notice}"), width), *style));
        }
        let footer = if visible.is_empty() {
            "  [ ^a Add ] \u{b7} esc close"
        } else {
            "  [ ^a Add ] \u{b7} [ ^d Delete ] \u{b7} up/dn select \u{b7} enter edit \u{b7} esc close"
        };
        lines.push((clipped(footer, width), TextStyle::Muted));
        (lines, cursor_row, cursor_col)
    }

    fn paste(&mut self, text: &str) {
        let text: String = text.chars().filter(|ch| !ch.is_control()).collect();
        match &mut self.view {
            View::List => {
                self.filter.push_str(&text);
                self.selected = 0;
            }
            View::Form(form) => {
                if let Some(field) = form.field() {
                    field.insert(&text);
                }
            }
            View::Delete(_) => {}
        }
    }

    /// Returns `false` when the panel closes.
    fn key(&mut self, key: KeyEvent) -> Result<bool> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match &mut self.view {
            View::List => {
                self.notice = None;
                let visible = self.visible();
                let last = visible.len().saturating_sub(1);
                let selected = self.selected.min(last);
                let current = visible.get(selected).map(|saved| (*saved).clone());
                self.selected = selected;
                match (key.code, current) {
                    (KeyCode::Esc, _) => return Ok(false),
                    (KeyCode::Up, _) => self.selected = selected.saturating_sub(1),
                    (KeyCode::Down, _) => self.selected = (selected + 1).min(last),
                    (KeyCode::Char('a'), _) if control => {
                        self.view = View::Form(Form::new(None, self.ssh));
                    }
                    (KeyCode::Char('d'), Some(saved)) if control => {
                        self.view = View::Delete(saved);
                    }
                    (KeyCode::Enter, Some(saved)) => {
                        self.view = View::Form(Form::new(Some(&saved), self.ssh));
                    }
                    (KeyCode::Backspace, _) => {
                        self.filter.pop();
                        self.selected = 0;
                    }
                    (KeyCode::Char(ch), _) if !control => {
                        self.filter.push(ch);
                        self.selected = 0;
                    }
                    _ => {}
                }
            }
            View::Delete(saved) => match key.code {
                KeyCode::Esc => self.view = View::List,
                KeyCode::Enter => {
                    let result = connections::delete(&self.data_dir, saved);
                    self.notice = Some(match result {
                        Ok(()) => (format!("Deleted {}", saved.name), TextStyle::Success),
                        Err(error) => (format!("{error:#}"), TextStyle::Accent),
                    });
                    self.view = View::List;
                    self.rows = connections::list(&self.data_dir, self.ssh)?;
                }
                _ => {}
            },
            View::Form(form) => {
                form.error = None;
                let count = parts(&form.kind).len();
                match key.code {
                    KeyCode::Esc => self.view = View::List,
                    KeyCode::Enter => {
                        let cwd = self.workspace.to_string_lossy();
                        let previous = form.previous.as_deref();
                        match connections::save(&self.data_dir, previous, &form.saved(), &cwd) {
                            Ok(name) => {
                                self.view = View::List;
                                self.filter.clear();
                                self.rows = connections::list(&self.data_dir, self.ssh)?;
                                let at = self.rows.iter().position(|saved| saved.name == name);
                                self.selected = at.unwrap_or(0);
                                self.notice = Some((format!("Saved {name}"), TextStyle::Success));
                            }
                            Err(error) => form.error = Some(format!("{error:#}")),
                        }
                    }
                    KeyCode::Tab => form.selected = (form.selected + 1) % count,
                    KeyCode::BackTab => form.selected = (form.selected + count - 1) % count,
                    KeyCode::Up => form.selected = form.selected.saturating_sub(1),
                    KeyCode::Down => form.selected = (form.selected + 1).min(count - 1),
                    code => match (form.field(), code) {
                        (Some(field), _) => field.key(key),
                        (None, KeyCode::Left) => form.step_kind(ENGINES.len() - 1),
                        (None, KeyCode::Right) => form.step_kind(1),
                        _ => {}
                    },
                }
            }
        }
        Ok(true)
    }
}

fn render_form(
    form: &Form,
    mut lines: Vec<DisplayLine>,
    width: usize,
) -> (Vec<DisplayLine>, usize, usize) {
    lines.push((String::new(), TextStyle::Plain));
    let room = width.saturating_sub(3 + LABEL_WIDTH).max(4);
    let (mut cursor_row, mut cursor_col) = (0, 0);
    for (index, part) in parts(&form.kind).iter().enumerate() {
        let selected = index == form.selected;
        let mut cursor = 0;
        let text = if *part == Part::Kind {
            format!("\u{2039} {} \u{203a}", form.kind)
        } else {
            let field = &form.fields[*part as usize - 1];
            let masked = *part == Part::Password;
            let shown: Vec<char> = (field.chars.iter())
                .map(|ch| if masked { '\u{2022}' } else { *ch })
                .collect();
            // Scroll so that the cursor stays visible in a narrow terminal.
            let mut first = 0;
            let cells = |from: usize| -> usize {
                (shown[from..field.cursor].iter())
                    .map(|ch| ch.width().unwrap_or(0))
                    .sum()
            };
            while selected && cells(first) >= room {
                first += 1;
            }
            cursor = if selected { cells(first) } else { 0 };
            if shown.is_empty() {
                let hint = placeholder(*part, &form.kind);
                if hint.is_empty() {
                    String::new()
                } else {
                    format!("({hint})")
                }
            } else {
                shown[first..].iter().collect()
            }
        };
        let (marker, style) = if selected {
            cursor_row = lines.len();
            cursor_col = 2 + LABEL_WIDTH + cursor;
            (">", TextStyle::Selected)
        } else {
            (" ", TextStyle::Plain)
        };
        let line = format!("{marker} {:<LABEL_WIDTH$}{text}", label(*part, &form.kind));
        lines.push((clipped(&line, width), style));
    }
    lines.push((String::new(), TextStyle::Plain));
    if let Some(error) = &form.error {
        lines.push((clipped(&format!("  {error}"), width), TextStyle::Accent));
    }
    let hint = if form.part() == Part::Kind {
        "  left/right change type \u{b7} tab next field \u{b7} [ enter save ] \u{b7} [ esc cancel ]"
    } else {
        "  tab next field \u{b7} ^u clear \u{b7} [ enter save ] \u{b7} [ esc cancel ]"
    };
    lines.push((clipped(hint, width), TextStyle::Muted));
    (lines, cursor_row, cursor_col)
}

/// The panel behind a command, or None for another command.
pub(crate) fn command(line: &str, data_dir: &Path, workspace: &Path) -> Option<Result<()>> {
    let ssh = match line.trim() {
        "/db-config" => false,
        "/ssh-config" => true,
        _ => return None,
    };
    Some(if crate::terminal::picker::available() {
        run(data_dir, workspace, ssh)
    } else {
        text(data_dir, ssh).map(|text| command_eprintln!("{text}"))
    })
}

/// The list for terminals without a panel.
fn text(data_dir: &Path, ssh: bool) -> Result<String> {
    let rows = connections::list(data_dir, ssh)?;
    if rows.is_empty() {
        return Ok("No saved connections.".into());
    }
    let rows: Vec<String> = (rows.iter())
        .map(|saved| format!("{}  {}", saved.name, detail(saved)))
        .collect();
    Ok(rows.join("\n"))
}

fn run(data_dir: &Path, workspace: &Path, ssh: bool) -> Result<()> {
    let mut panel = Panel::load(data_dir, workspace, ssh)?;
    let mut screen = PanelScreen::enter()?;
    let mut reader = Reader::new()?;
    loop {
        let (cols, rows) = crate::terminal::size();
        let (lines, row, col) = panel.render(cols as usize, rows as usize);
        let editing = match &panel.view {
            View::List => true,
            View::Form(form) => form.part() != Part::Kind,
            View::Delete(_) => false,
        };
        screen.frame.draw(&lines, editing.then_some((row, col)))?;
        match reader.next(Duration::from_millis(100))? {
            Some(Event::Resize(_, rows)) => screen.frame.resized(rows)?,
            Some(Event::Paste(text)) => panel.paste(&text),
            Some(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                let interrupt =
                    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL);
                if interrupt || !panel.key(key)? {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    fn press(panel: &mut Panel, keys: &[KeyEvent]) {
        for key in keys {
            assert!(panel.key(*key).unwrap());
        }
    }

    fn fill(panel: &mut Panel, values: &[&str]) {
        for value in values {
            panel.paste(value);
            press(panel, &[KeyCode::Tab.into()]);
        }
    }

    fn screen(panel: &Panel) -> String {
        let (lines, row, col) = panel.render(90, 24);
        assert!(row < lines.len() && lines.len() <= 24 && col < 90);
        lines.into_iter().map(|(text, _)| text + "\n").collect()
    }

    #[test]
    fn ssh_connections_are_added_renamed_and_deleted_without_showing_passwords() {
        let root = tempfile::tempdir().unwrap();
        let mut panel = Panel::load(root.path(), root.path(), true).unwrap();
        assert!(screen(&panel).contains("No saved connections. Press ^a to add one."));
        press(&mut panel, &[control('a')]);
        assert!(screen(&panel).contains("password     (none: log in with a key)"));
        fill(&mut panel, &["box", "root@10.0.0.2", "", "", "hunter2"]);
        let form = screen(&panel);
        assert!(!form.contains("hunter2") && form.contains("\u{2022}".repeat(7).as_str()));
        press(&mut panel, &[KeyCode::Enter.into()]);
        let list = screen(&panel);
        assert!(
            list.contains("> box   root@10.0.0.2 \u{b7} password"),
            "{list}"
        );
        assert!(list.contains("Saved box"));

        // Editing keeps the password; a wrong value keeps the form open.
        press(&mut panel, &[KeyCode::Enter.into(), control('u')]);
        fill(&mut panel, &["build", "", "0"]);
        press(&mut panel, &[KeyCode::Enter.into()]);
        assert!(screen(&panel).contains("Invalid port"));
        press(&mut panel, &[KeyCode::Up.into(), control('u')]);
        panel.paste("2222");
        press(&mut panel, &[KeyCode::Enter.into()]);
        let rows = connections::list(root.path(), true).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((&*rows[0].name, &*rows[0].password), ("build", "hunter2"));
        assert!(screen(&panel).contains("root@10.0.0.2:2222"));

        press(&mut panel, &[control('d')]);
        assert!(screen(&panel).contains("Delete connection build?"));
        press(&mut panel, &[KeyCode::Enter.into()]);
        assert!(connections::list(root.path(), true).unwrap().is_empty());
        assert!(!panel.key(KeyCode::Esc.into()).unwrap());
    }

    #[test]
    fn database_form_follows_the_chosen_type() {
        let root = tempfile::tempdir().unwrap();
        let mut panel = Panel::load(root.path(), root.path(), false).unwrap();
        press(&mut panel, &[control('a'), KeyCode::Right.into()]);
        assert!(screen(&panel).contains("\u{2039} postgres \u{203a}"));
        assert!(screen(&panel).contains("port         (5432)"));
        press(&mut panel, &[KeyCode::Tab.into()]);
        fill(&mut panel, &["shop", "db.local", "", "app", "", "orders"]);
        press(&mut panel, &[KeyCode::Enter.into()]);
        let list = screen(&panel);
        assert!(
            list.contains("shop   postgres  app@db.local:5432/orders"),
            "{list}"
        );

        // SQLite has only a name and a file; the rest is dropped.
        press(&mut panel, &[KeyCode::Enter.into(), KeyCode::Right.into()]);
        let form = screen(&panel);
        assert!(
            form.contains("file         orders") && !form.contains("host"),
            "{form}"
        );
        press(&mut panel, &[KeyCode::Enter.into()]);
        let rows = connections::list(root.path(), false).unwrap();
        assert_eq!((&*rows[0].kind, &*rows[0].host), ("sqlite", ""));
        assert!(rows[0].target.ends_with("orders") && rows[0].target.len() > 6);
    }

    #[test]
    fn the_cursor_stays_visible_in_a_long_field() {
        let mut form = Form::new(None, true);
        form.fields[0].insert(&"长名字 x".repeat(30));
        let (lines, row, col) = render_form(&form, Vec::new(), 40);
        assert!(row < lines.len() && col < 40);
        assert!(lines.iter().all(|(text, _)| text.width() <= 40));
    }
}
