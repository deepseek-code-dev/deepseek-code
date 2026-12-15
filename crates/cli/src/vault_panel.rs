//! Local-only vault management. Credential fields never pass through the REPL editor.
use crate::provider_panel::PanelScreen;
use crate::terminal::input::editor::{clipped, Screen, TextStyle};
use crate::terminal::paste_input::Reader;
use anyhow::{ensure, Result};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use deepseek_code_core::runtime::RuntimePaths;
use deepseek_code_vault::{Entry, Kind, Policy, State, Vault, Zeroizing};
use std::io::{self, IsTerminal};
use std::time::Duration;

pub const LOCAL_ONLY: &str =
    "Type /vault alone at an idle local terminal. Never send credentials in chat.";
pub const REJECTED: &str = "/vault [arguments rejected]";

pub fn is_command(text: &str) -> bool {
    text.split_whitespace().next() == Some("/vault")
}

// Discard arguments before rendering, saving a draft or taking an undo snapshot.
pub fn has_arguments(chars: &[char]) -> bool {
    let chars = &chars[chars.iter().take_while(|ch| ch.is_whitespace()).count()..];
    matches!(chars, ['/', 'v', 'a', 'u', 'l', 't', separator, tail @ ..]
        if separator.is_whitespace() && tail.iter().any(|c| !c.is_whitespace()))
}

fn public_name(name: &str) -> Result<String, &'static str> {
    if (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        Ok(name.into())
    } else {
        Err("Use a public name of 1–64 ASCII letters, digits, . _ -")
    }
}

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Print public entry metadata only.
    List,
    /// Read credentials privately in the terminal.
    Add {
        #[arg(value_parser = public_name)]
        name: Option<String>,
    },
    /// Keep the existing username or secret by leaving its field blank.
    Update {
        #[arg(value_parser = public_name)]
        name: String,
    },
    /// Confirm removal in the terminal.
    Delete {
        #[arg(value_parser = public_name)]
        name: String,
    },
    /// Print the vault's redacted access log.
    Audit,
}

pub fn run(paths: &RuntimePaths, command: Option<&Command>) -> Result<()> {
    ensure!(
        std::env::var_os(crate::remote_host::HOST_ENV).is_none(),
        "{LOCAL_ONLY}"
    );
    let read_only = matches!(command, Some(Command::List | Command::Audit));
    if !read_only {
        ensure!(
            crate::terminal::picker::available() && io::stdout().is_terminal(),
            "{LOCAL_ONLY}"
        );
    }
    if !paths.data_dir.try_exists()? {
        if read_only {
            return Ok(());
        }
        ensure!(
            matches!(command, None | Some(Command::Add { .. })),
            "Entry not found."
        );
        std::fs::create_dir_all(&paths.data_dir)?;
    }
    let vault =
        Vault::open(&paths.data_dir).map_err(|_| anyhow::anyhow!("Cannot open the vault."))?;
    let state = vault
        .state()
        .map_err(|_| anyhow::anyhow!("Cannot read vault state."))?;
    if read_only {
        match state {
            State::New => return Ok(()),
            State::Locked => {
                if !Panel::open()?.unlock(&vault, State::Locked)? {
                    return Ok(());
                }
            }
            State::Unlocked => {}
        }
        let lines = if matches!(command, Some(Command::Audit)) {
            vault.audit()?
        } else {
            vault.list()?.iter().map(summary).collect()
        };
        for line in lines {
            println!("{}", printable(&line));
        }
        return Ok(());
    }

    ensure!(
        !matches!(state, State::New) || matches!(command, None | Some(Command::Add { .. })),
        "Entry not found."
    );
    let mut panel = Panel::open()?;
    if !panel.unlock(&vault, state)? {
        return Ok(());
    }
    match command {
        Some(Command::Add { name }) => panel.edit(&vault, Form::new(name.as_deref())),
        Some(Command::Update { name } | Command::Delete { name }) => {
            let entry = vault
                .list()?
                .into_iter()
                .find(|e| &e.name == name)
                .ok_or_else(|| anyhow::anyhow!("Entry not found."))?;
            if matches!(command, Some(Command::Delete { .. })) {
                panel.delete(&vault, &entry)
            } else {
                panel.edit(&vault, Form::update(entry))
            }
        }
        None => panel.list(&vault),
        _ => unreachable!(),
    }
}

fn summary(entry: &Entry) -> String {
    format!(
        "{}  {}  {}  {}  {}  expires: {}  {}",
        entry.name,
        entry.kind,
        entry.policy,
        entry.target,
        entry.operations.join(","),
        entry
            .expires_at
            .map_or_else(|| "never".into(), |s| s.to_string()),
        entry.description
    )
}

fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

struct Panel {
    reader: Reader,
    screen: Screen,
    _guard: PanelScreen,
}

fn cancelled(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.code == KeyCode::Esc ||
        (key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c' | 'C'))))
}

fn confirmed(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press && matches!(key.code, KeyCode::Char('y' | 'Y')) && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT))
}

impl Panel {
    fn open() -> Result<Self> {
        ensure!(
            crate::terminal::picker::available() && std::env::var("TERM").as_deref() != Ok("dumb"),
            "{LOCAL_ONLY}"
        );
        let guard = PanelScreen::enter()?;
        Ok(Self {
            reader: Reader::new()?,
            screen: Screen::default(),
            _guard: guard,
        })
    }

    fn next(
        &mut self,
        title: &str,
        rows: &[String],
        index: usize,
        hint: &str,
    ) -> Result<Option<Event>> {
        loop {
            let (width, height) = crate::terminal::size();
            let width = width.saturating_sub(1) as usize;
            let visible = height.saturating_sub(3).max(1) as usize;
            let start = index.saturating_sub(visible - 1);
            let mut lines = vec![(
                clipped(&format!("Vault · {title}"), width),
                TextStyle::Accent,
            )];
            for (i, row) in rows.iter().enumerate().skip(start).take(visible) {
                let style = if i == index {
                    TextStyle::Selected
                } else {
                    TextStyle::Plain
                };
                lines.push((clipped(row, width), style));
            }
            lines.push((clipped(hint, width), TextStyle::Muted));
            self.screen
                .draw(&lines, (index - start + 1).min(lines.len() - 1), 0)?;
            loop {
                if crate::signals::terminating() {
                    return Ok(None);
                }
                let Some(event) = self.reader.next(Duration::from_millis(100))? else {
                    continue;
                };
                match event {
                    Event::Resize(_, h) => {
                        self.screen.resized(h)?;
                        self.screen.reflow();
                        break;
                    }
                    Event::Key(key) if key.kind == KeyEventKind::Release => continue,
                    _ if cancelled(&event) => return Ok(None),
                    Event::Key(_) | Event::Paste(_) => return Ok(Some(event)),
                    _ => continue,
                }
            }
        }
    }

    fn password(&mut self, title: &str) -> Result<Option<Zeroizing<String>>> {
        let mut value = Zeroizing::new(String::new());
        loop {
            let row = format!("Master password: {}", mask(&value));
            let Some(event) = self.next(
                title,
                &[row],
                0,
                "Enter continue · Ctrl+U clear · Esc cancel",
            )?
            else {
                return Ok(None);
            };
            if matches!(event, Event::Key(key) if key.code == KeyCode::Enter) {
                return Ok(Some(value));
            }
            input(&mut value, event, false);
        }
    }

    fn unlock(&mut self, vault: &Vault, state: State) -> Result<bool> {
        match state {
            State::New => loop {
                let choices = ["K  OS keyring".into(), "M  Master password".into()];
                let Some(event) =
                    self.next("Choose protection", &choices, 0, "K / M · Esc cancel")?
                else {
                    return Ok(false);
                };
                if let Event::Key(key) = event {
                    match key.code {
                        KeyCode::Char('k' | 'K') => {
                            vault.initialize(None).map_err(|_| anyhow::anyhow!("Cannot create vault. Check OS keyring access or use a master password."))?;
                            break;
                        }
                        KeyCode::Char('m' | 'M') => {
                            let Some(password) =
                                self.password("New master password · 12+ characters")?
                            else {
                                return Ok(false);
                            };
                            ensure!(
                                password.trim().chars().count() >= 12,
                                "Use at least 12 characters."
                            );
                            let Some(confirm) = self.password("Confirm master password")? else {
                                return Ok(false);
                            };
                            ensure!(
                                password.as_str() == confirm.as_str(),
                                "Passwords did not match."
                            );
                            vault.initialize(Some(&password)).map_err(|_| anyhow::anyhow!("Cannot create vault. Check password requirements and file permissions."))?;
                            break;
                        }
                        _ => {}
                    }
                }
            },
            State::Locked => {
                let Some(password) = self.password("Unlock · leave blank for OS keyring")? else {
                    return Ok(false);
                };
                vault
                    .unlock(&password)
                    .map_err(|_| anyhow::anyhow!("Cannot unlock the vault."))?;
            }
            State::Unlocked => {}
        }
        Ok(true)
    }

    fn list(&mut self, vault: &Vault) -> Result<()> {
        let mut index = 0;
        loop {
            let entries = vault.list()?;
            let mut rows: Vec<_> = entries.iter().map(summary).collect();
            if rows.is_empty() {
                rows.push("No credentials yet. Press A to add one.".into());
            }
            index = index.min(rows.len() - 1);
            loop {
                let Some(event) = self.next(
                    "Credentials",
                    &rows,
                    index,
                    "↑↓ select · A add · E edit · D delete · H audit · L lock · Esc close",
                )?
                else {
                    return Ok(());
                };
                let Event::Key(key) = event else { continue };
                match key.code {
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(rows.len() - 1),
                    KeyCode::Char('a' | 'A') => {
                        self.edit(vault, Form::new(None))?;
                        break;
                    }
                    KeyCode::Char('e' | 'E') | KeyCode::Enter if !entries.is_empty() => {
                        self.edit(vault, Form::update(entries[index].clone()))?;
                        break;
                    }
                    KeyCode::Char('d' | 'D') if !entries.is_empty() => {
                        self.delete(vault, &entries[index])?;
                        break;
                    }
                    KeyCode::Char('h' | 'H') => {
                        let mut audit = vault.audit()?;
                        if audit.is_empty() {
                            audit.push("No events".into());
                        }
                        let mut offset = 0;
                        while let Some(event) =
                            self.next("Audit", &audit, offset, "↑↓ scroll · Esc back")?
                        {
                            if let Event::Key(key) = event {
                                match key.code {
                                    KeyCode::Up => offset = offset.saturating_sub(1),
                                    KeyCode::Down => offset = (offset + 1).min(audit.len() - 1),
                                    _ => {}
                                }
                            }
                        }
                    }
                    KeyCode::Char('l' | 'L') => {
                        vault.lock();
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
    }

    fn edit(&mut self, vault: &Vault, mut form: Form) -> Result<()> {
        let mut error = None;
        loop {
            let title = if form.scope_changed() {
                "New kind/target · re-enter secret and Basic username"
            } else if form.editing {
                "Edit · blank username/secret keeps existing value"
            } else {
                "Add · metadata is public"
            };
            let Some(event) = self.next(
                title,
                &form.rows(),
                form.index,
                error.take().unwrap_or_else(|| form.hint()),
            )?
            else {
                return Ok(());
            };
            if form.change(event) {
                match form.save(vault) {
                    Ok(()) => return Ok(()),
                    Err(message) => error = Some(message),
                }
            }
        }
    }

    fn delete(&mut self, vault: &Vault, entry: &Entry) -> Result<()> {
        if self
            .next(
                "Confirm deletion",
                &[summary(entry)],
                0,
                "Y delete permanently · any other key cancels",
            )?
            .as_ref()
            .is_some_and(confirmed)
        {
            vault.delete(&entry.name)?;
        }
        Ok(())
    }
}

fn mask(text: &str) -> &'static str {
    if text.is_empty() {
        ""
    } else {
        "••••••••"
    }
}

fn input(value: &mut String, event: Event, multiline: bool) {
    match event {
        Event::Paste(text) => {
            let text = Zeroizing::new(text);
            value.extend(
                text.chars()
                    .filter(|c| !c.is_control() || (multiline && *c == '\n')),
            );
        }
        Event::Key(key) => match key.code {
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => value.clear(),
            KeyCode::Backspace => {
                value.pop();
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !c.is_control() =>
            {
                value.push(c)
            }
            _ => {}
        },
        _ => {}
    }
}

fn cycle<T: Copy + Eq>(choices: &[T], selected: &mut T, forward: bool) {
    let i = choices.iter().position(|item| item == selected).unwrap();
    let delta = if forward { 1 } else { choices.len() - 1 };
    *selected = choices[(i + delta) % choices.len()];
}

struct Form {
    editing: bool,
    original_scope: (Kind, String),
    index: usize,
    entry: Entry,
    operations: String,
    expires: String,
    username: Zeroizing<String>,
    secret: Zeroizing<String>,
}

impl Form {
    fn new(name: Option<&str>) -> Self {
        Self {
            editing: false,
            index: usize::from(name.is_some()),
            ..Self::update(Entry {
                name: name.unwrap_or_default().into(),
                ..Entry::default()
            })
        }
    }

    fn update(entry: Entry) -> Self {
        Self {
            editing: true,
            original_scope: (entry.kind, entry.target.clone()),
            index: 1,
            operations: entry.operations.join(","),
            expires: entry.expires_at.map(|s| s.to_string()).unwrap_or_default(),
            entry,
            username: Zeroizing::default(),
            secret: Zeroizing::default(),
        }
    }

    fn scope_changed(&self) -> bool {
        self.editing
            && (self.original_scope.0 != self.entry.kind
                || self.original_scope.1 != self.entry.target)
    }

    fn rows(&self) -> Vec<String> {
        vec![
            format!("Name         {}", self.entry.name),
            format!("Description  {}", self.entry.description),
            format!("Type         ‹ {} ›", self.entry.kind),
            format!("Target       {}", self.entry.target),
            format!("Operations   {}", self.operations),
            format!("Policy       ‹ {} ›", self.entry.policy),
            format!("Expires      {}", self.expires),
            format!("Username     {}", mask(&self.username)),
            format!("Secret       {}", mask(&self.secret)),
        ]
    }

    fn hint(&self) -> &'static str {
        match self.index {
            0 => "Name: 1–64 letters, digits, . _ - · Tab next · Ctrl+S save · Esc cancel",
            2 => "←→ type · SSH keys and databases are storage only · Tab next · Ctrl+S save",
            3 if matches!(self.entry.kind, Kind::Database | Kind::SshKey) => {
                "Hostname or blank · storage only · Ctrl+U clear · Tab next"
            }
            3 => "Exact HTTPS URL, no credentials or wildcards · Ctrl+U clear · Tab next",
            4 if matches!(self.entry.kind, Kind::Database | Kind::SshKey) => {
                "Leave blank for storage only · Ctrl+U clear · Tab next"
            }
            4 => "GET,POST or pages.list,pages.create,pages.deploy · Tab next · Ctrl+U clear",
            5 => "←→ Auto / Ask / Deny · applies only to granted operations · Tab next",
            6 => "Unix seconds or blank for never · Ctrl+U clear · Tab next",
            _ => "↑↓ / Tab move · Ctrl+U clear · Ctrl+S save · Esc cancel",
        }
    }

    fn change(&mut self, event: Event) -> bool {
        if let Event::Key(key) = &event {
            match key.code {
                KeyCode::Up | KeyCode::BackTab => self.index = (self.index + 8) % 9,
                KeyCode::Down | KeyCode::Tab | KeyCode::Enter => self.index = (self.index + 1) % 9,
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => return true,
                KeyCode::Left | KeyCode::Right => {
                    let forward = key.code == KeyCode::Right;
                    match self.index {
                        2 => cycle(Kind::ALL, &mut self.entry.kind, forward),
                        5 => cycle(Policy::ALL, &mut self.entry.policy, forward),
                        _ => {}
                    }
                }
                _ => self.type_field(event),
            }
        } else {
            self.type_field(event);
        }
        false
    }

    fn type_field(&mut self, event: Event) {
        let value: &mut String = match self.index {
            0 if !self.editing => &mut self.entry.name,
            1 => &mut self.entry.description,
            3 => &mut self.entry.target,
            4 => &mut self.operations,
            6 => &mut self.expires,
            7 => &mut self.username,
            8 => &mut self.secret,
            _ => return,
        };
        input(
            value,
            event,
            self.index == 8 && self.entry.kind == Kind::SshKey,
        );
    }

    fn save(&mut self, vault: &Vault) -> Result<(), &'static str> {
        public_name(&self.entry.name)?;
        if self.entry.description.chars().count() > 256 {
            return Err("Limit description to 256 characters.");
        }
        let entries = vault.list().map_err(|_| "Cannot check existing entries.")?;
        if entries.iter().any(|e| e.name == self.entry.name) != self.editing {
            return Err("Name already used or entry removed. Reopen the list.");
        }
        if (!self.editing || self.scope_changed())
            && (self.secret.is_empty()
                || (self.entry.kind == Kind::Basic && self.username.is_empty()))
        {
            return Err("Enter a new secret and, for Basic, a username.");
        }
        self.entry.operations = self
            .operations
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        self.entry.expires_at = if self.expires.is_empty() {
            None
        } else {
            Some(
                self.expires
                    .parse()
                    .map_err(|_| "Use Unix seconds or leave expiration blank.")?,
            )
        };
        vault
            .save(
                &self.entry,
                (!self.username.is_empty()).then_some(self.username.as_str()),
                (!self.secret.is_empty()).then_some(self.secret.as_str()),
            )
            .map_err(|_| "Save failed. Check name, description, target, operations and expiration.")
    }
}

#[cfg(test)]
mod tests;
