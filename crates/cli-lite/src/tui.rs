//! A chat in the normal screen, so the terminal keeps the transcript.
//!
//! The input line and the approval read keys in raw mode. While the model or a
//! command runs, the terminal only stops echoing: Ctrl+C then reaches curl as
//! a signal, and `bash` ends the group of its command.
use crate::agent::{turn, Host, Stop};
use crate::context::Conversation;
use crate::prompt::Input;
use anyhow::Result;
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use crossterm::style::{Color, ResetColor, SetForegroundColor};
use crossterm::terminal::{self, Clear, ClearType};
use crossterm::{cursor, execute, queue};
use deepseek_code_provider_client::Client;
use deepseek_code_tui::markdown::{hanging_indent, wrap_styled, MarkdownStream};
use deepseek_code_tui::{style, text};
use serde_json::Value;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// The person watches and can stop it, so a turn may take more steps than `-p`.
const REQUESTS: usize = 32;
const OUTPUT_ROWS: usize = 8;
const HELP: &str = "/new starts over, /compact compresses the context, /exit leaves.
Alt+Enter or \\ then Enter adds a line, Up recalls a prompt.
Ctrl+C clears the input, stops a turn, and pressed twice on an empty input leaves.
The chat is kept in memory only. Commands run as you, without a sandbox.";

static ORIGINAL: OnceLock<libc::termios> = OnceLock::new();

fn attributes() -> Option<libc::termios> {
    let mut state = std::mem::MaybeUninit::uninit();
    (unsafe { libc::tcgetattr(libc::STDIN_FILENO, state.as_mut_ptr()) } == 0)
        .then(|| unsafe { state.assume_init() })
}

fn restore() {
    if let Some(state) = ORIGINAL.get() {
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, state) };
    }
    let _ = execute!(
        io::stdout(),
        DisableBracketedPaste,
        ResetColor,
        cursor::Show
    );
}

/// No echo and no line editing, but Ctrl+C is still a signal.
struct Quiet;
impl Quiet {
    fn enter() -> Self {
        if let Some(mut state) = ORIGINAL.get().copied() {
            state.c_lflag &= !(libc::ECHO | libc::ICANON);
            // Suspending would leave the shell without echo.
            state.c_cc[libc::VSUSP] = 0;
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &state) };
        }
        Self
    }
}
impl Drop for Quiet {
    fn drop(&mut self) {
        restore();
    }
}

struct Raw;
impl Raw {
    fn enter() -> Result<Self> {
        terminal::enable_raw_mode()?;
        let raw = Self;
        execute!(io::stdout(), EnableBracketedPaste)?;
        Ok(raw)
    }
}
impl Drop for Raw {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
        restore();
    }
}

/// Columns that never touch the right edge, where terminals wrap.
fn width() -> usize {
    let (columns, _) = terminal::size().unwrap_or((80, 24));
    (columns as usize).saturating_sub(1).max(8)
}

fn paint(color: Color, text: &str) -> String {
    if std::env::var_os("NO_COLOR").is_some() {
        return text.to_owned();
    }
    format!("{}{text}{}", SetForegroundColor(color), ResetColor)
}

fn say(color: Color, text: &str) {
    for line in text.lines() {
        for row in text::wrap_words(line, width()) {
            println!("{}", paint(color, &row));
        }
    }
}

fn report(error: &anyhow::Error) {
    let color = if error.is::<Stop>() {
        style::muted()
    } else {
        Color::Red
    };
    say(color, &format!("{error:#}."));
}

fn show_markdown(source: &str) {
    let width = width();
    let mut markdown = MarkdownStream::new(std::env::var_os("NO_COLOR").is_none());
    markdown.set_width(width);
    let mut rows: Vec<String> = source
        .lines()
        .flat_map(|line| markdown.line(line))
        .collect();
    rows.extend(markdown.finish());
    for row in rows {
        let indent = " ".repeat(hanging_indent(&row).min(width / 2));
        for part in wrap_styled(&row, "", &indent, width) {
            println!("{part}");
        }
    }
}

/// The command exactly as it runs. Characters that could hide or reorder a
/// part of it are shown as escapes.
fn visible(command: &str) -> String {
    let mut out = String::new();
    for ch in command.chars() {
        match ch {
            '\n' | '\'' | '"' | '\\' => out.push(ch),
            _ => out.extend(ch.escape_debug()),
        }
    }
    out
}

fn control(key: &KeyEvent, code: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(code)
}

struct Chat {
    /// Started with `--ask`.
    confirms: bool,
    /// Asks before the next command.
    asking: bool,
    interrupted: Arc<AtomicBool>,
}

impl Chat {
    /// Ctrl+C pressed just after a result arrived still ends the turn here.
    fn check(&self) -> Result<()> {
        if self.interrupted.load(Ordering::Relaxed) {
            return Err(Stop("Interrupted").into());
        }
        Ok(())
    }
}

impl Host for Chat {
    fn approve(&mut self, command: &str) -> Result<()> {
        self.check()?;
        println!("{}", paint(style::accent(), "● Bash"));
        for row in text::wrap_detail(&visible(command), width() - 2) {
            println!("  {row}");
        }
        if !self.asking {
            return Ok(());
        }
        say(
            style::muted(),
            "Run it and send its output to the model? y = run, a = run all in this chat, n = refuse",
        );
        let _raw = Raw::enter()?;
        // Keys typed before the question was visible do not answer it.
        unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
        while event::poll(Duration::ZERO)? {
            event::read()?;
        }
        loop {
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if control(&key, 'c') || control(&key, 'd') {
                return Err(Stop("Command refused").into());
            }
            if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                continue;
            }
            match key.code {
                KeyCode::Char('y' | 'Y') => return Ok(()),
                KeyCode::Char('a' | 'A') => {
                    self.asking = false;
                    return Ok(());
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                    return Err(Stop("Command refused").into())
                }
                _ => {}
            }
        }
    }

    fn wait(&mut self, label: &str, run: &dyn Fn() -> Result<Value>) -> Result<Value> {
        self.check()?;
        let _quiet = Quiet::enter();
        let (done, waiting) = mpsc::channel::<()>();
        let result = std::thread::scope(|scope| {
            scope.spawn(move || {
                let start = Instant::now();
                let _ = execute!(io::stdout(), cursor::Hide);
                for frame in ['·', '✢', '✳', '✶', '✻', '✶', '✳', '✢'].iter().cycle()
                {
                    let line = format!(
                        "{frame} {label}… {}s · Ctrl+C to stop",
                        start.elapsed().as_secs()
                    );
                    let line = paint(style::accent(), text::clip_cells(&line, width()));
                    print!("\r{line}{}", Clear(ClearType::UntilNewLine));
                    let _ = io::stdout().flush();
                    if waiting.recv_timeout(Duration::from_millis(150))
                        != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
                print!("\r{}", Clear(ClearType::UntilNewLine));
                let _ = execute!(io::stdout(), cursor::Show);
            });
            let result = run();
            drop(done);
            result
        });
        // A result that is already here stays, even after a late Ctrl+C.
        if result.is_err() {
            self.check()?;
        }
        result
    }

    fn note(&mut self, text: &str) {
        if !text.is_empty() {
            show_markdown(text);
        }
    }

    fn finished(&mut self, result: &Result<Value>) {
        let value = match result {
            Ok(value) => value,
            // The turn reports these itself.
            Err(error) if error.is::<Stop>() => return,
            Err(error) => return say(Color::Red, &format!("  {error}")),
        };
        let output = value["output"].as_str().unwrap_or_default().trim_end();
        let rows = text::wrap_detail(output, width() - 2);
        for row in rows.iter().take(OUTPUT_ROWS).filter(|_| !output.is_empty()) {
            println!("  {}", paint(style::muted(), row));
        }
        let mut notes = Vec::new();
        if rows.len() > OUTPUT_ROWS {
            notes.push(format!("{} more rows", rows.len() - OUTPUT_ROWS));
        }
        if value["truncated"] == true {
            notes.push("output cut at 16 KiB".into());
        }
        match value["exit_code"].as_i64() {
            Some(0) if output.is_empty() => notes.push("no output".into()),
            Some(0) => {}
            Some(code) => notes.push(format!("exit code {code}")),
            None => notes.push("ended by a signal".into()),
        }
        if !notes.is_empty() {
            println!("  {}", paint(style::muted(), &notes.join(" · ")));
        }
    }

    fn compacted(&mut self, before: usize, after: usize) {
        say(
            style::muted(),
            &format!("Context compressed: about {before} → {after} tokens."),
        );
    }

    fn continues_after_failure(&self) -> bool {
        true
    }
}

/// What is on screen of the input line: the width of each row and the row the
/// cursor is on.
#[derive(Default)]
struct Drawn {
    widths: Vec<usize>,
    row: usize,
}

impl Drawn {
    /// Goes to the first row. After a resize the terminal has wrapped the rows
    /// again, so count them in the new width.
    fn erase(&self, out: &mut impl Write) -> io::Result<()> {
        let columns = terminal::size().map_or(80, |size| size.0.max(1) as usize);
        let above: usize = self.widths[..self.row.min(self.widths.len())]
            .iter()
            .map(|cells| cells.div_ceil(columns).max(1))
            .sum();
        queue!(out, cursor::MoveToColumn(0))?;
        if above > 0 {
            queue!(out, cursor::MoveUp(above as u16))?;
        }
        queue!(out, Clear(ClearType::FromCursorDown))
    }

    fn draw(&mut self, input: &Input, hint: &str) -> io::Result<()> {
        let mut out = io::stdout().lock();
        queue!(out, terminal::BeginSynchronizedUpdate)?;
        self.erase(&mut out)?;
        let (rows, row, col) = input.layout(width() - 2);
        // A long prompt shows the rows around the cursor.
        let height = terminal::size().map_or(24, |size| size.1 as usize);
        let room = height.saturating_sub(2).max(1);
        let first = (row + 1).saturating_sub(room);
        self.widths.clear();
        for (index, (_, text)) in rows.iter().enumerate().skip(first).take(room) {
            let mark = if index == 0 { "❯ " } else { "  " };
            if index > first {
                write!(out, "\r\n")?;
            }
            write!(out, "{}{text}", paint(style::accent(), mark))?;
            self.widths.push(2 + text.width());
        }
        self.row = row - first;
        let mut below = self.widths.len() - 1 - self.row;
        if !hint.is_empty() {
            let hint = text::clip_cells(hint, width());
            write!(out, "\r\n{}", paint(style::muted(), hint))?;
            below += 1;
        }
        if below > 0 {
            queue!(out, cursor::MoveUp(below as u16))?;
        }
        queue!(
            out,
            cursor::MoveToColumn(col as u16 + 2),
            terminal::EndSynchronizedUpdate
        )?;
        out.flush()
    }
}

/// The next prompt; `None` to leave.
fn read(input: &mut Input) -> Result<Option<String>> {
    let _raw = Raw::enter()?;
    let mut drawn = Drawn::default();
    let mut leaving = false;
    loop {
        let hint = if leaving {
            "Press Ctrl+C again to leave"
        } else {
            ""
        };
        drawn.draw(input, hint)?;
        let event = event::read()?;
        let key = match event {
            Event::Paste(text) => {
                input.insert(&text);
                leaving = false;
                continue;
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            _ => continue,
        };
        if control(&key, 'c') {
            if input.text().is_empty() && leaving {
                break;
            }
            leaving = input.text().is_empty();
            input.set("");
            continue;
        }
        leaving = false;
        let rows = width() - 2;
        match key.code {
            KeyCode::Char('d') if control(&key, 'd') => {
                if input.text().is_empty() {
                    break;
                }
                input.delete();
            }
            KeyCode::Char(code) if key.modifiers.contains(KeyModifiers::CONTROL) => match code {
                'a' => input.home(),
                'e' => input.end(),
                'b' => input.left(),
                'f' => input.right(),
                'w' => input.delete_word(),
                'u' => input.delete_to_start(),
                'k' => input.delete_to_end(),
                'h' => input.backspace(),
                'j' => input.insert("\n"),
                'p' => input.vertical(false, rows),
                'n' => input.vertical(true, rows),
                _ => {}
            },
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                input.insert("\n")
            }
            KeyCode::Enter => {
                if input.continue_line() || input.text().trim().is_empty() {
                    continue;
                }
                input.end_of_text();
                drawn.draw(input, "")?;
                print!("\r\n");
                return Ok(Some(input.send()));
            }
            KeyCode::Char(code) if !key.modifiers.contains(KeyModifiers::ALT) => {
                input.insert(code.encode_utf8(&mut [0; 4]))
            }
            KeyCode::Tab => input.insert("\t"),
            KeyCode::Backspace => input.backspace(),
            KeyCode::Delete => input.delete(),
            KeyCode::Left => input.left(),
            KeyCode::Right => input.right(),
            KeyCode::Home => input.home(),
            KeyCode::End => input.end(),
            KeyCode::Up => input.vertical(false, rows),
            KeyCode::Down => input.vertical(true, rows),
            _ => {}
        }
    }
    let mut out = io::stdout();
    drawn.erase(&mut out)?;
    out.flush()?;
    Ok(None)
}

pub fn run(model: &Client, name: &str, ask: bool) -> Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    if let Some(state) = attributes() {
        let _ = ORIGINAL.set(state);
    }
    let interrupted = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(SIGINT, interrupted.clone())?;
    let mut signals = signal_hook::iterator::Signals::new([SIGTERM, SIGHUP])?;
    std::thread::spawn(move || {
        if let Some(signal) = signals.forever().next() {
            restore();
            std::process::exit(128 + signal);
        }
    });
    // The small build aborts on a panic, without running the guards.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));

    println!(
        "{} {}",
        paint(
            style::accent(),
            concat!("✻ dclite ", env!("CARGO_PKG_VERSION"))
        ),
        text::clipped(name, width().saturating_sub(16))
    );
    say(
        style::muted(),
        &match (ask, unsafe { libc::geteuid() }) {
            (true, _) => "Asks before every Bash command. /help for keys.".to_owned(),
            (_, user) => format!(
                "Runs Bash commands without asking{}. Start with --ask to confirm them. /help for keys.",
                if user == 0 { ", as root" } else { "" }
            ),
        },
    );
    let mut input = Input::default();
    let mut talk = Conversation::default();
    let mut chat = Chat {
        confirms: ask,
        asking: ask,
        interrupted,
    };
    loop {
        println!();
        let Some(prompt) = read(&mut input)? else {
            return Ok(());
        };
        match prompt.trim() {
            "/exit" | "/quit" => return Ok(()),
            "/new" | "/clear" => {
                talk = Conversation::default();
                chat.asking = chat.confirms;
                say(style::muted(), "New chat.");
                continue;
            }
            "/compact" => {
                chat.interrupted.store(false, Ordering::Relaxed);
                match talk.compact(model, &mut chat, true) {
                    Ok(true) => {}
                    Ok(false) => say(style::muted(), "Nothing to compress."),
                    Err(error) => report(&error),
                }
                continue;
            }
            "/help" => {
                say(style::muted(), HELP);
                continue;
            }
            // A path is a prompt; a lone unknown word is a mistyped command.
            word if word.starts_with('/') && !word[1..].contains(['/', ' ', '\n']) => {
                say(Color::Red, "Unknown command. Try /help.");
                continue;
            }
            _ => {}
        }
        println!();
        chat.interrupted.store(false, Ordering::Relaxed);
        match turn(model, &mut talk, prompt.clone(), &mut chat, REQUESTS) {
            Ok(answer) => show_markdown(&answer),
            Err(error) => {
                report(&error);
                if talk.retract() {
                    // Nothing was answered, so offer the prompt again.
                    input.set(&prompt);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_characters_of_a_command_are_shown() {
        assert_eq!(
            visible("echo '中文' \"a\\n\"\nrm x\r\x1b[2K\u{202e}\t"),
            "echo '中文' \"a\\n\"\nrm x\\r\\u{1b}[2K\\u{202e}\\t"
        );
    }
}
