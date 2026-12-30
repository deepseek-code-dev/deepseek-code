//! Local-only vault management. Credential fields never pass through the REPL editor.
use crate::terminal::input::editor::{clipped, DisplayLine, TextStyle};
use crate::terminal::panel::PanelScreen;
use crate::terminal::paste_input::Reader;
use crate::terminal::picker::wrap_actions;
use anyhow::{ensure, Result};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use deepseek_code_core::runtime::RuntimePaths;
use deepseek_code_vault::{valid_name, Entry, Fields, State, Vault, Zeroizing};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

pub const LOCAL_ONLY: &str =
    "Type /vault alone in the local terminal. Use /otp alone between turns. Never send credentials or codes in chat.";
/// Each process unlocks a master password for itself, so this one being locked
/// says nothing about a running session.
const OWN_LOCK: &str = "Only this separate process is locked; a dcl session may have the Vault unlocked. Inside a session, run `dc-vault` directly by name in the built-in shell.";
const UNLOCKED_DURING_TURN: &str = "Vault unlocked. If the running turn still cannot use it, send your request again when it ends.";
pub const REJECTED: &str = "/vault [arguments rejected]";

pub fn is_command(text: &str) -> bool {
    matches!(text.split_whitespace().next(), Some("/vault" | "/otp"))
}

/// Only the originating local terminal may diagnose its lock. An error or a
/// concurrent unlock is not evidence that another executor can use the Vault.
pub(crate) fn hint(
    paths: &RuntimePaths,
) -> Option<deepseek_code_core::services::session_worker::VaultHint> {
    use deepseek_code_core::services::session_worker::VaultHint;
    if std::env::var_os(crate::remote_host::HOST_ENV).is_some()
        || std::env::var_os(deepseek_code_core::services::background_sessions::CONTROL_ENV)
            .is_some()
    {
        return None;
    }
    let vault = Vault::frontend(&paths.data_dir).ok()?;
    if vault.available_to_frontend() {
        return None;
    }
    match vault.state().ok()? {
        State::Locked => Some(VaultHint::Locked),
        State::New => Some(VaultHint::NotConfigured),
        State::Unlocked => None,
    }
}

// Discard arguments before rendering, saving a draft or taking an undo snapshot.
pub fn has_arguments(chars: &[char]) -> bool {
    let chars = &chars[chars.iter().take_while(|ch| ch.is_whitespace()).count()..];
    matches!(chars, ['/', 'v', 'a', 'u', 'l', 't', separator, tail @ ..] | ['/', 'o', 't', 'p', separator, tail @ ..]
        if separator.is_whitespace() && tail.iter().any(|c| !c.is_whitespace()))
}

pub async fn otp(paths: &RuntimePaths, session: &str) -> Result<bool> {
    ensure!(
        std::env::var_os(crate::remote_host::HOST_ENV).is_none()
            && std::env::var_os(deepseek_code_core::services::background_sessions::CONTROL_ENV)
                .is_none(),
        "{LOCAL_ONLY}"
    );
    let mut panel = Panel::open()?;
    deepseek_code_core::tools::browser_frontend::enter_otp(&paths.data_dir, session, |top, field| {
        let mut code = Zeroizing::new(String::new());
        loop {
            let rows = [format!("Page: {top}"), format!("Send to: {field}"), masked_input("Code: ", &code, true)];
            // Never ask the user to approve an origin whose suffix is clipped.
            let event = panel.next("Verify both origins", &rows, (2, rows[2].width()),
                &["Enter fill once (site may submit) · Esc cancel"]).ok()??;
            if confirmed(&event) {
                let (width, height) = crate::terminal::size();
                if height < 10 || width < 50 || rows.iter().any(|row| row.width() + 6 >= width as usize) {
                    return None;
                }
                return Some(code);
            }
            input(&mut code, event, false);
        }
    }).await
}

fn public_name(name: &str) -> Result<String, &'static str> {
    if valid_name(name) {
        Ok(name.into())
    } else {
        Err("Use a public name of 1–64 ASCII letters, digits, . _ -")
    }
}

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Print public entry metadata only.
    List {
        #[arg(value_parser = public_name)]
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Look up a named field.
    Get {
        #[arg(value_parser = public_name)]
        name: String,
        #[arg(value_parser = public_name)]
        field: String,
        #[arg(long)]
        json: bool,
    },
    /// Check for an entry or field.
    Exists {
        #[arg(value_parser = public_name)]
        name: String,
        #[arg(value_parser = public_name)]
        field: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show vault state without prompting for a password.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Print the vault's redacted access log.
    Audit {
        #[arg(value_parser = public_name)]
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Run a trusted program with vault references. It can read resolved values.
    Run {
        #[arg(long, value_name = "PATH")]
        env_file: Option<PathBuf>,
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Read credentials privately in the terminal.
    Add {
        #[arg(value_parser = public_name)]
        name: Option<String>,
    },
    /// Leave a value blank to keep the existing value for that field name.
    Update {
        #[arg(value_parser = public_name)]
        name: String,
    },
    /// Confirm removal in the terminal.
    Delete {
        #[arg(value_parser = public_name)]
        name: String,
    },
}

impl Command {
    fn query(&self) -> Option<Vec<String>> {
        let (verb, name, field, json) = match self {
            Self::List { name, json } => ("list", name.as_ref(), None, json),
            Self::Get { name, field, json } => ("get", Some(name), Some(field), json),
            Self::Exists { name, field, json } => ("exists", Some(name), field.as_ref(), json),
            Self::Status { json } => ("status", None, None, json),
            Self::Audit { name, json } => ("audit", name.as_ref(), None, json),
            _ => return None,
        };
        let mut args = vec![verb.to_owned()];
        args.extend(name.cloned());
        args.extend(field.cloned());
        if *json {
            args.push("--json".into());
        }
        Some(args)
    }
}

pub fn run(paths: &RuntimePaths, command: Option<&Command>) -> Result<i32> {
    run_inner(paths, command, false)
}

/// A foreground listener can unlock its own Vault, never borrow a REPL's unlock.
pub fn unlock_for_watch(paths: &RuntimePaths) -> Result<()> {
    ensure!(
        std::env::var_os(crate::remote_host::HOST_ENV).is_none()
            && std::env::var_os(deepseek_code_core::services::background_sessions::CONTROL_ENV).is_none()
            && crate::terminal::picker::available()
            && io::stdout().is_terminal()
            && std::env::var("TERM").as_deref() != Ok("dumb"),
        "--unlock-vault requires a local interactive terminal"
    );
    let vault = Vault::open(&paths.data_dir)?;
    let state = vault.state()?;
    ensure!(state != State::New, "No Vault configured");
    if state == State::Locked {
        ensure!(Panel::open()?.unlock(&vault, state)?, "Vault unlock cancelled");
    }
    Ok(())
}

/// `/vault` typed while a turn runs. Returns what to tell the user. The turn
/// keeps the access it started with: unlocking lends it nothing.
pub fn run_during_turn(paths: &RuntimePaths) -> Option<String> {
    let available = || {
        Vault::frontend(&paths.data_dir).is_ok_and(|vault| vault.available_to_frontend())
    };
    let before = available();
    match run_interactive(paths) {
        Err(error) => Some(format!("Vault: {error}")),
        Ok(_) if !before && available() => Some(UNLOCKED_DURING_TURN.into()),
        Ok(_) => None,
    }
}

pub fn run_interactive(paths: &RuntimePaths) -> Result<i32> {
    ensure!(
        std::env::var_os(deepseek_code_core::services::background_sessions::CONTROL_ENV).is_none(),
        "{LOCAL_ONLY}"
    );
    run_inner(paths, None, true)
}

fn run_inner(paths: &RuntimePaths, command: Option<&Command>, repl: bool) -> Result<i32> {
    ensure!(
        std::env::var_os(crate::remote_host::HOST_ENV).is_none(),
        "{LOCAL_ONLY}"
    );
    let interactive = crate::terminal::picker::available()
        && io::stdout().is_terminal()
        && std::env::var("TERM").as_deref() != Ok("dumb");
    let query = command.and_then(Command::query);
    let management = query.is_none() && !matches!(command, Some(Command::Run { .. }));
    if management {
        ensure!(interactive, "{LOCAL_ONLY}");
    }
    if !paths.data_dir.try_exists()? {
        ensure!(
            !management || matches!(command, None | Some(Command::Add { .. })),
            "Entry not found."
        );
        std::fs::create_dir_all(&paths.data_dir)?;
    }
    let mut vault = if repl {
        Vault::frontend(&paths.data_dir)
    } else {
        Vault::open(&paths.data_dir)
    }
    .map_err(|_| anyhow::anyhow!("Cannot open the vault."))?;
    let state = vault
        .state()
        .map_err(|_| anyhow::anyhow!("Cannot read vault state."))?;
    if state == State::Locked && vault.is_peer() {
        // The agent stopped between discovery and opening the panel.
        vault = Vault::open(&paths.data_dir)?;
    }
    if !management
        && state == State::Locked
        && interactive
        && !matches!(command, Some(Command::Status { .. }))
        && !Panel::open()?.unlock(&vault, state)?
    {
        return Ok(1);
    }
    if let Some(Command::Run { env_file, command }) = command {
        return deepseek_code_vault::run(&vault, env_file.as_deref(), command);
    }
    if let Some(args) = query {
        // An unlock in this terminal has already happened above.
        if !repl && vault.state().is_ok_and(|state| state == State::Locked) {
            command_eprintln!("{OWN_LOCK}");
        }
        let (output, code) = deepseek_code_vault::command(&vault, &args)?;
        let mut stdout = crate::terminal_output::stdout_locked();
        stdout.write_all(output.as_bytes())?;
        stdout.flush()?;
        return Ok(code);
    }

    ensure!(
        !matches!(state, State::New) || matches!(command, None | Some(Command::Add { .. })),
        "Entry not found."
    );
    let mut panel = Panel::open()?;
    if !panel.unlock(&vault, state)? {
        return Ok(0);
    }
    if repl && state != State::Unlocked {
        vault.share_frontend()?;
    }
    match command {
        Some(Command::Add { name }) => panel.add(&vault, name.as_deref()),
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
        None => panel.list(&mut vault),
        _ => unreachable!(),
    }?;
    Ok(0)
}

fn summary(entry: &Entry) -> String {
    let state = if entry.enabled { "enabled" } else { "disabled" };
    let mut text = format!("{}  ·  {state}  ·  {}", entry.name, entry.fields.join(", "));
    if let Some(expires) = entry.expires_at {
        text.push_str(&format!("  ·  expires: {expires}"));
    }
    if !entry.description.is_empty() {
        text.push_str(&format!("  ·  {}", printable(&entry.description)));
    }
    text
}

fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

struct Panel {
    reader: Reader,
    screen: PanelScreen,
}

enum PasswordPrompt {
    Create,
    Unlock,
    Manage,
    AutoUnlock,
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Add,
    Edit,
    Delete,
}

impl Change {
    fn from_key(code: KeyCode, has_entry: bool) -> Option<Self> {
        match code {
            KeyCode::Char('e' | 'E') | KeyCode::Enter if has_entry => Some(Self::Edit),
            KeyCode::Char('a' | 'A') | KeyCode::Enter => Some(Self::Add),
            KeyCode::Char('d' | 'D') if has_entry => Some(Self::Delete),
            _ => None,
        }
    }
}

fn cancelled(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.code == KeyCode::Esc ||
        (key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c' | 'C'))))
}

fn confirmed(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press && matches!(key.code, KeyCode::Char('y' | 'Y')) && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT))
}

const WARNING: &str = "Warning: Any program can use enabled values.";
const CODE_HOST: &[&str] = &["token", "username", "password", "apikey"];
const API_SERVICE: &[&str] = &["apikey", "username", "password"];
const PLATFORMS: &[(&str, &[&str])] = &[
    ("GitHub", CODE_HOST),
    (
        "Cloudflare",
        &["token", "apikey", "account_id", "username", "password"],
    ),
    ("Google", &["apikey", "username", "password", "token"]),
    ("Gitee", CODE_HOST),
    ("GitLab", CODE_HOST),
    ("DeepSeek", API_SERVICE),
    ("OpenAI", API_SERVICE),
    ("Anthropic", API_SERVICE),
    ("OpenCode", API_SERVICE),
];

fn render(
    title: &str,
    rows: &[String],
    (index, column): (usize, usize),
    footer: &[&str],
    (cols, height): (u16, u16),
) -> (Vec<DisplayLine>, usize, usize) {
    let width = cols.saturating_sub(1) as usize;
    let height = height as usize;
    let gap = height >= 6;
    let mut lines = vec![(
        clipped(&format!("  Vault · {title}"), width),
        TextStyle::Accent,
    )];
    if gap {
        lines.push((String::new(), TextStyle::Plain));
    }
    let available = height.saturating_sub(lines.len() + usize::from(gap));
    let hints: Vec<_> = footer
        .iter()
        .flat_map(|text| wrap_actions(text, width.saturating_sub(2)))
        .take(available.saturating_sub(rows.len().min(2)))
        .collect();
    let visible = available.saturating_sub(hints.len()).max(1);
    let start = index
        .saturating_sub(visible / 2)
        .min(rows.len().saturating_sub(visible));
    let row = lines.len() + index - start;
    for (i, text) in rows.iter().enumerate().skip(start).take(visible) {
        let (prefix, style) = if i == index {
            ("› ", TextStyle::Selected)
        } else {
            ("  ", TextStyle::Plain)
        };
        lines.push((clipped(&format!("{prefix}{text}"), width), style));
    }
    if gap {
        lines.push((String::new(), TextStyle::Plain));
    }
    for hint in hints {
        lines.push((clipped(&format!("  {hint}"), width), TextStyle::Muted));
    }
    let col = if column == 0 { 1 } else { column + 2 };
    let col = col.min(lines[row].0.width());
    (lines, row, col)
}

impl Panel {
    fn open() -> Result<Self> {
        ensure!(
            crate::terminal::picker::available() && std::env::var("TERM").as_deref() != Ok("dumb"),
            "{LOCAL_ONLY}"
        );
        let screen = PanelScreen::enter()?;
        Ok(Self {
            reader: Reader::new()?,
            screen,
        })
    }

    fn next(
        &mut self,
        title: &str,
        rows: &[String],
        focus: (usize, usize),
        footer: &[&str],
    ) -> Result<Option<Event>> {
        loop {
            let (lines, row, col) = render(title, rows, focus, footer, crate::terminal::size());
            // A zero focus column identifies a selection, not a text field.
            self.screen
                .frame
                .draw(&lines, (focus.1 != 0).then_some((row, col)))?;
            loop {
                if crate::signals::terminating() {
                    return Ok(None);
                }
                let Some(event) = self.reader.next(Duration::from_millis(100))? else {
                    continue;
                };
                match event {
                    Event::Resize(_, h) => {
                        self.screen.frame.resized(h)?;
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

    fn password(
        &mut self,
        prompt: PasswordPrompt,
        mut error: Option<&'static str>,
    ) -> Result<Option<Zeroizing<String>>> {
        let creating = matches!(prompt, PasswordPrompt::Create);
        let mut password = Zeroizing::new(String::new());
        let mut confirm = Zeroizing::new(String::new());
        let mut index = 0;
        loop {
            let (title, help, actions) = match prompt {
                PasswordPrompt::Create => (
                    "New master password",
                    "Use at least 12 characters.",
                    if index == 0 {
                        "Enter next · ↑↓ switch · Ctrl+U clear · Esc cancel"
                    } else {
                        "Enter create · ↑↓ switch · Ctrl+U clear · Esc cancel"
                    },
                ),
                PasswordPrompt::Unlock => (
                    "Unlock",
                    "Leave blank to use the OS keyring.",
                    "Enter unlock · Ctrl+U clear · Esc cancel",
                ),
                PasswordPrompt::Manage => (
                    "Verify master password",
                    "Allow changes until you close this panel. Other terminals stay unlocked.",
                    "Enter verify · Ctrl+U clear · Esc cancel",
                ),
                PasswordPrompt::AutoUnlock => (
                    "Automatic unlock",
                    "Enter the master password to turn on automatic unlock.",
                    "Enter confirm · Ctrl+U clear · Esc cancel",
                ),
            };
            let mut rows = vec![masked_input("Master password:  ", &password, index == 0)];
            if creating {
                rows.push(masked_input("Confirm password: ", &confirm, index == 1));
            }
            let focus = (index, rows[index].width());
            let Some(event) = self.next(
                title,
                &rows,
                focus,
                &[error.take().unwrap_or(help), actions],
            )?
            else {
                return Ok(None);
            };
            if let Event::Key(key) = event {
                match key.code {
                    KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab if creating => {
                        index = 1 - index;
                        continue;
                    }
                    KeyCode::Enter if !creating => return Ok(Some(password)),
                    KeyCode::Enter => {
                        if password.trim().chars().count() < 12 {
                            index = 0;
                            error = Some("Password too short. Use at least 12 characters.");
                        } else if index == 0 {
                            index = 1;
                        } else if password.as_str() != confirm.as_str() {
                            confirm = Zeroizing::new(String::new());
                            error = Some("Passwords do not match. Confirm again.");
                        } else {
                            return Ok(Some(password));
                        }
                        continue;
                    }
                    _ => {}
                }
            }
            let value = if index == 0 {
                &mut password
            } else {
                &mut confirm
            };
            input(value, event, false);
        }
    }

    fn unlock(&mut self, vault: &Vault, state: State) -> Result<bool> {
        match state {
            State::New => {
                let choices = [
                    "OS keyring        [K]".into(),
                    "Master password   [M]".into(),
                ];
                let help = [
                    "Keep the key in your system keyring.",
                    "Choose a password to unlock the vault.",
                ];
                let mut index = 0;
                let use_keyring = loop {
                    let Some(event) = self.next(
                        "Choose protection",
                        &choices,
                        (index, 0),
                        &[help[index], "↑↓ select · Enter confirm · Esc cancel"],
                    )?
                    else {
                        return Ok(false);
                    };
                    let Event::Key(key) = event else { continue };
                    match key.code {
                        KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab => {
                            index = 1 - index;
                        }
                        KeyCode::Char('k' | 'K') => break true,
                        KeyCode::Char('m' | 'M') => break false,
                        KeyCode::Enter => break index == 0,
                        _ => {}
                    }
                };
                if use_keyring {
                    vault.initialize(None).map_err(|_| anyhow::anyhow!("Cannot create vault. Check OS keyring access or use a master password."))?;
                } else {
                    let Some(password) = self.password(PasswordPrompt::Create, None)? else {
                        return Ok(false);
                    };
                    vault.initialize(Some(&password)).map_err(|_| anyhow::anyhow!("Cannot create vault. Check password requirements and file permissions."))?;
                }
            }
            State::Locked => {
                let mut error = None;
                loop {
                    let Some(password) = self.password(PasswordPrompt::Unlock, error)? else {
                        return Ok(false);
                    };
                    if vault.unlock(&password).is_ok() {
                        break;
                    }
                    error = Some("Cannot unlock the vault. Check the password and try again.");
                }
            }
            State::Unlocked => {}
        }
        Ok(true)
    }

    /// Turns the automatic unlock on, after the master password, or off.
    fn auto_unlock(&mut self, vault: &mut Vault) -> Result<Option<&'static str>> {
        let on = vault.unlocks_automatically();
        let (row, help) = if on {
            ("Ask for the master password again", "The key kept on this computer is deleted.")
        } else {
            (
                "Unlock when dcl starts, lock when the last one closes",
                "The key is kept in a file. Any program you run, and any copy of this data directory, can open the vault.",
            )
        };
        if !self
            .next("Automatic unlock", &[row.into()], (0, 0), &[help, "Y confirm · any other key cancels"])?
            .as_ref()
            .is_some_and(confirmed)
        {
            return Ok(None);
        }
        if on {
            vault.disable_auto_unlock()?;
            return Ok(Some("Automatic unlock is off."));
        }
        let mut error = None;
        while let Some(password) = self.password(PasswordPrompt::AutoUnlock, error)? {
            if vault.enable_auto_unlock(&password).is_ok() {
                return Ok(Some("Automatic unlock is on."));
            }
            error = Some("Cannot turn it on. Check the password; a system keyring vault does not need it.");
        }
        Ok(None)
    }

    fn verify_management(&mut self, vault: &mut Vault) -> Result<bool> {
        let mut error = None;
        while let Some(password) = self.password(PasswordPrompt::Manage, error)? {
            if vault.authorize_management(&password).is_ok() {
                return Ok(true);
            }
            ensure!(
                vault.state()? == State::Unlocked,
                "Vault locked. Reopen /vault."
            );
            error = Some("Cannot verify the master password. Try again or press Esc to cancel.");
        }
        Ok(false)
    }

    fn list(&mut self, vault: &mut Vault) -> Result<()> {
        let mut index = 0;
        let mut notice: Option<String> = None;
        loop {
            let entries = vault.list()?;
            let mut rows: Vec<_> = entries.iter().map(summary).collect();
            let shortcuts = if rows.is_empty() {
                rows.push("+ Add credential".into());
                "Enter/A add"
            } else {
                "↑↓ select · Enter edit · C copy · A add · D delete"
            };
            let (title, lock) = if vault.unlocks_automatically() {
                ("Credentials · Unlocks at startup", "L lock all")
            } else if !vault.can_manage() {
                (
                    "Credentials · Shared · Master password required for changes",
                    "L lock all",
                )
            } else if vault.is_peer() {
                ("Credentials · Shared until reboot or lock", "L lock all")
            } else {
                ("Credentials", "L lock")
            };
            let actions = format!("{shortcuts} · H audit · T auto-unlock · {lock} · Esc close");
            index = index.min(rows.len() - 1);
            loop {
                let Some(event) = self.next(
                    title,
                    &rows,
                    (index, 0),
                    &[notice.take().as_deref().unwrap_or(WARNING), &actions],
                )?
                else {
                    return Ok(());
                };
                let Event::Key(key) = event else { continue };
                if let Some(change) = Change::from_key(key.code, !entries.is_empty()) {
                    if !vault.can_manage() {
                        if !self.verify_management(vault)? {
                            break;
                        }
                        // Another terminal may have changed the selection during verification.
                        if change != Change::Add && vault.list()?.get(index) != entries.get(index) {
                            notice = Some("Credential changed. Select it again.".into());
                            break;
                        }
                    }
                    match change {
                        Change::Add => self.add(vault, None)?,
                        Change::Edit => self.edit(vault, Form::update(entries[index].clone()))?,
                        Change::Delete => self.delete(vault, &entries[index])?,
                    }
                    break;
                }
                match key.code {
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(rows.len() - 1),
                    KeyCode::Char('c' | 'C') if !entries.is_empty() => {
                        notice = self.copy(vault, &entries[index])?;
                    }
                    KeyCode::Char('h' | 'H') => {
                        let mut audit = vault.audit()?;
                        if audit.is_empty() {
                            audit.push("No events".into());
                        }
                        let mut offset = 0;
                        while let Some(event) =
                            self.next("Audit", &audit, (offset, 0), &["↑↓ scroll · Esc back"])?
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
                    KeyCode::Char('t' | 'T') => {
                        if let Some(done) = self.auto_unlock(vault)? {
                            if !vault.unlocks_automatically() {
                                return Ok(());
                            }
                            notice = Some(done.into());
                        }
                        break;
                    }
                    KeyCode::Char('l' | 'L') => {
                        vault.lock_frontend()?;
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
    }

    /// Puts one field on the clipboard. The value is never drawn.
    fn copy(&mut self, vault: &Vault, entry: &Entry) -> Result<Option<String>> {
        let mut index = 0;
        while entry.fields.len() > 1 {
            let Some(event) = self.next(
                &format!("Copy from {}", entry.name),
                &entry.fields,
                (index, 0),
                &["↑↓ select · Enter copy · Esc back"],
            )?
            else {
                return Ok(None);
            };
            let Event::Key(key) = event else { continue };
            match key.code {
                KeyCode::Up => index = index.saturating_sub(1),
                KeyCode::Down => index = (index + 1).min(entry.fields.len() - 1),
                KeyCode::Enter => break,
                _ => {}
            }
        }
        let Some(field) = entry.fields.get(index) else {
            return Ok(None);
        };
        let copied = copy_field(vault, &entry.name, field, crate::extended_commands::copy_text);
        Ok(Some(match copied {
            Ok(()) => format!("Copied {field}. Clear the clipboard after use."),
            Err(message) => message.into(),
        }))
    }

    fn add(&mut self, vault: &Vault, name: Option<&str>) -> Result<()> {
        if name.is_some() {
            return self.edit(vault, Form::new(name));
        }
        let mut rows = vec!["Custom       Choose your own fields".into()];
        for (label, fields) in PLATFORMS {
            rows.push(format!("{label:<13}{}", fields.join(", ")));
        }
        let mut index = 0;
        while let Some(event) = self.next(
            "Choose platform",
            &rows,
            (index, 0),
            &["↑↓ select · Enter continue · Esc cancel"],
        )? {
            let Event::Key(key) = event else { continue };
            match key.code {
                KeyCode::Up | KeyCode::BackTab => index = (index + rows.len() - 1) % rows.len(),
                KeyCode::Down | KeyCode::Tab => index = (index + 1) % rows.len(),
                KeyCode::Enter => {
                    let name = (index > 0).then(|| PLATFORMS[index - 1].0.to_ascii_lowercase());
                    return self.edit(vault, Form::new(name.as_deref()));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn edit(&mut self, vault: &Vault, mut form: Form) -> Result<()> {
        let mut error = None;
        loop {
            let title = if form.original_name.is_some() {
                "Edit credential"
            } else {
                "Add credential"
            };
            let (rows, focus) = form.rows();
            let Some(event) = self.next(
                title,
                &rows,
                focus,
                &[
                    error.take().unwrap_or_else(|| form.hint()),
                    WARNING,
                    "↑↓/Tab move · Ctrl+S save · Esc cancel",
                ],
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
                (0, 0),
                &["Y delete permanently · any other key cancels"],
            )?
            .as_ref()
            .is_some_and(confirmed)
        {
            vault.delete(&entry.name)?;
        }
        Ok(())
    }
}

fn copy_field(
    vault: &Vault,
    name: &str,
    field: &str,
    copy: impl FnOnce(&str) -> Result<()>,
) -> Result<(), &'static str> {
    let value = vault
        .resolve_field(name, field)
        .map_err(|_| "Not copied. The credential is disabled, expired or locked.")?;
    copy(&value).map_err(|_| "Not copied. No clipboard is available in this terminal.")
}

fn masked_input(label: &str, text: &str, focused: bool) -> String {
    let count = if focused {
        text.chars().count()
    } else if text.is_empty() {
        0
    } else {
        8
    };
    format!("{label}{}", "•".repeat(count))
}

fn input(value: &mut String, event: Event, multiline: bool) {
    match event {
        Event::Paste(text) => {
            let text = Zeroizing::new(text);
            value.extend(
                text.chars()
                    .filter(|c| !c.is_control() || (multiline && matches!(c, '\n' | '\t'))),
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

#[derive(Default)]
struct Field {
    name: String,
    value: Zeroizing<String>,
}

const FIRST_FIELD: usize = 4;

struct Form {
    original_name: Option<String>,
    index: usize,
    entry: Entry,
    expires: String,
    presets: Vec<Field>,
    fields: Vec<Field>,
}

impl Form {
    fn new(name: Option<&str>) -> Self {
        let mut presets = Vec::new();
        if let Some((_, names)) = PLATFORMS
            .iter()
            .find(|(label, _)| label.eq_ignore_ascii_case(name.unwrap_or_default()))
        {
            for field in *names {
                presets.push(Field {
                    name: field.to_string(),
                    ..Field::default()
                });
            }
        }
        let custom = presets.is_empty();
        Self {
            original_name: None,
            index: if custom {
                usize::from(name.is_some())
            } else {
                FIRST_FIELD
            },
            entry: Entry {
                name: name.unwrap_or_default().into(),
                ..Entry::default()
            },
            expires: String::new(),
            presets,
            fields: if custom {
                vec![Field::default()]
            } else {
                vec![]
            },
        }
    }

    fn update(entry: Entry) -> Self {
        Self {
            original_name: Some(entry.name.clone()),
            index: 0,
            presets: Vec::new(),
            fields: entry
                .fields
                .iter()
                .map(|name| Field {
                    name: name.clone(),
                    ..Field::default()
                })
                .collect(),
            expires: entry.expires_at.map(|s| s.to_string()).unwrap_or_default(),
            entry,
        }
    }

    fn first_custom(&self) -> usize {
        FIRST_FIELD + self.presets.len()
    }

    fn add_index(&self) -> usize {
        self.first_custom() + self.fields.len() * 2
    }

    fn rows(&self) -> (Vec<String>, (usize, usize)) {
        let expires = if self.expires.is_empty() && self.index != 3 {
            "Never"
        } else {
            &self.expires
        };
        let enabled = if self.entry.enabled { "Yes" } else { "No" };
        let mut rows = vec![
            format!("Name         {}", self.entry.name),
            format!("Description  {}", printable(&self.entry.description)),
            format!("Enabled      ‹ {enabled} ›"),
            format!("Expires      {expires}"),
        ];
        let mut selected = self.index;
        let mut column = None;
        if !self.presets.is_empty() {
            rows.push(String::new());
            selected += usize::from(self.index >= FIRST_FIELD);
            for (i, field) in self.presets.iter().enumerate() {
                rows.push(masked_input(
                    &format!("{:<13}", field.name),
                    &field.value,
                    self.index == FIRST_FIELD + i,
                ));
            }
        }
        for (i, field) in self.fields.iter().enumerate() {
            let name_index = self.first_custom() + 2 * i;
            rows.push(String::new());
            selected += usize::from(self.index >= name_index);
            rows.push(format!("Field {:<7}{}", i + 1, field.name));
            let focused = self.index == name_index + 1;
            let mut row = masked_input("  Value      ", &field.value, focused);
            if focused {
                column = Some(row.width());
            }
            if field.value.is_empty() && self.entry.fields.contains(&field.name) {
                row.push_str("•••••••• (blank keeps existing value)");
            }
            rows.push(row);
        }
        rows.push(String::new());
        selected += usize::from(self.index >= self.add_index());
        rows.push("+ Add field  Ctrl+A".into());
        rows.push("Save         Ctrl+S".into());
        let column = match self.index {
            2 => 0,
            i if i >= self.add_index() => 0,
            _ => column.unwrap_or_else(|| rows[selected].width()),
        };
        (rows, (selected, column))
    }

    fn hint(&self) -> &'static str {
        match self.index {
            0 if self.original_name.is_some() => {
                "Ctrl+U clear name · Renaming invalidates old vault:// references"
            }
            0 => "Public name, e.g. github · Enter next",
            1 => "Public description (optional) · Ctrl+U clear",
            2 => "←→ toggle access to all fields",
            3 => "Unix seconds or blank for never · Ctrl+U clear",
            i if i == self.add_index() => "Enter to add another field",
            i if i > self.add_index() => "Enter to save this credential",
            i if i < self.first_custom() => {
                "Blank fields are skipped · Ctrl+U clear · Ctrl+A add field"
            }
            i if (i - self.first_custom()) % 2 == 0 => {
                "Public field name, e.g. username, password, token · Ctrl+D remove"
            }
            _ => "Ctrl+A add field · Ctrl+D remove field · Ctrl+U clear value",
        }
    }

    fn change(&mut self, event: Event) -> bool {
        if let Event::Key(key) = &event {
            let custom = self.first_custom();
            let add = self.add_index();
            let save = add + 1;
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            let enter = key.code == KeyCode::Enter && key.kind == KeyEventKind::Press;
            if (enter && self.index == save) || (ctrl && key.code == KeyCode::Char('s')) {
                return true;
            }
            if (enter && self.index == add) || (ctrl && key.code == KeyCode::Char('a')) {
                self.index = add;
                self.fields.push(Field::default());
                return false;
            }
            match key.code {
                KeyCode::Up | KeyCode::BackTab => {
                    self.index = self.index.checked_sub(1).unwrap_or(save);
                }
                KeyCode::Down | KeyCode::Tab | KeyCode::Enter => {
                    self.index = (self.index + 1) % (save + 1);
                }
                KeyCode::Char('d') if ctrl && (FIRST_FIELD..custom).contains(&self.index) => {
                    self.presets.remove(self.index - FIRST_FIELD);
                }
                KeyCode::Char('d') if ctrl && (custom..add).contains(&self.index) => {
                    let field = (self.index - custom) / 2;
                    self.fields.remove(field);
                    if self.fields.is_empty() && self.presets.is_empty() {
                        self.fields.push(Field::default());
                    }
                    self.index = custom + field.min(self.fields.len().saturating_sub(1)) * 2;
                }
                KeyCode::Left | KeyCode::Right if self.index == 2 => {
                    self.entry.enabled = !self.entry.enabled;
                }
                _ => self.type_field(event),
            }
        } else {
            self.type_field(event);
        }
        false
    }

    fn type_field(&mut self, event: Event) {
        let custom = self.first_custom();
        let value: &mut String = match self.index {
            0 => &mut self.entry.name,
            1 => &mut self.entry.description,
            3 => &mut self.expires,
            i if (FIRST_FIELD..custom).contains(&i) => {
                return input(&mut self.presets[i - FIRST_FIELD].value, event, true);
            }
            i if (custom..self.add_index()).contains(&i) => {
                let field = &mut self.fields[(i - custom) / 2];
                if (i - custom) % 2 == 0 {
                    &mut field.name
                } else {
                    return input(&mut field.value, event, true);
                }
            }
            _ => return,
        };
        input(value, event, false);
    }

    fn save(&mut self, vault: &Vault) -> Result<(), &'static str> {
        if let Err(message) = public_name(&self.entry.name) {
            self.index = 0;
            return Err(message);
        }
        if self.entry.description.chars().count() > 256 {
            self.index = 1;
            return Err("Limit description to 256 characters.");
        }
        let entries = vault.list().map_err(|_| "Cannot check existing entries.")?;
        let original = self.original_name.as_deref();
        if original.is_some_and(|name| !entries.iter().any(|e| e.name == name)) {
            return Err("Entry removed. Reopen the list.");
        }
        if original != Some(self.entry.name.as_str())
            && entries.iter().any(|e| e.name == self.entry.name)
        {
            self.index = 0;
            return Err("Name already used. Choose another name.");
        }
        let mut entry = self.entry.clone();
        entry.fields.clear();
        let mut values = Fields::new();
        for field in &self.presets {
            if !field.value.is_empty() {
                entry.fields.push(field.name.clone());
                values.insert(field.name.clone(), field.value.clone());
            }
        }
        for (i, field) in self.fields.iter().enumerate() {
            if let Err(message) = public_name(&field.name) {
                self.index = self.first_custom() + i * 2;
                return Err(message);
            }
            if entry.fields.contains(&field.name) {
                self.index = self.first_custom() + i * 2;
                return Err("Use distinct field names.");
            }
            if !field.value.is_empty() {
                values.insert(field.name.clone(), field.value.clone());
            } else if !self.entry.fields.contains(&field.name) {
                self.index = self.first_custom() + i * 2 + 1;
                return Err("Enter a value for each new or renamed field.");
            }
            entry.fields.push(field.name.clone());
        }
        if entry.fields.is_empty() {
            self.index = FIRST_FIELD;
            return Err("Fill at least one field.");
        }
        entry.expires_at = if self.expires.is_empty() {
            None
        } else {
            Some(self.expires.parse().map_err(|_| {
                self.index = 3;
                "Use Unix seconds or leave expiration blank."
            })?)
        };
        vault
            .save_from(original, &entry, &values)
            .map_err(|_| "Save failed. Check fields, description and expiration.")
    }
}

#[cfg(test)]
mod tests;
