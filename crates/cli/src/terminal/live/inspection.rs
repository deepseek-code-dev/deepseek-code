use super::*;

pub(super) struct AlternateCleanup;
impl Drop for AlternateCleanup {
    fn drop(&mut self) {
        let _ = execute!(crate::terminal_output::stderr(), terminal::LeaveAlternateScreen);
    }
}

pub(super) fn inspection_scroll(scroll: usize, event: &Event) -> usize {
    match event {
        Event::Key(key) if matches!(key.code, KeyCode::PageDown | KeyCode::PageUp) => {
            let height = crate::terminal::size().1.saturating_sub(2);
            let step = crate::terminal::page_step(height as usize);
            if key.code == KeyCode::PageUp { scroll.saturating_sub(step) } else { scroll.saturating_add(step) }
        }
        Event::Key(key) if key.code == KeyCode::Down => {
            scroll.saturating_add(1)
        }
        Event::Key(key) if key.code == KeyCode::Up => {
            scroll.saturating_sub(1)
        }
        Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollDown => scroll.saturating_add(3),
        Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollUp => scroll.saturating_sub(3),
        _ => scroll,
    }
}

/// Show the running-turn inspection layout from the idle prompt as well.
pub(crate) fn show_inspection(title: &str, text: &str) -> io::Result<()> {
    let was_raw = terminal::is_raw_mode_enabled()?;
    if !was_raw {
        terminal::enable_raw_mode()?;
    }
    let _raw = (!was_raw).then(|| RawGuard);
    execute!(crate::terminal_output::stderr(), terminal::EnterAlternateScreen)?;
    let _screen = AlternateCleanup;
    let mut reader = crate::terminal::paste_input::Reader::new()?;
    let title = format!("{title} · ↑/↓ scroll · Esc to close");
    let mut scroll = 0;
    draw_inspection(&title, text, false, scroll)?;
    loop {
        let Some(event) = reader.next(Duration::from_millis(100))? else {
            continue;
        };
        if matches!(&event, Event::Key(key) if key.kind == KeyEventKind::Release) {
            continue;
        }
        if matches!(&event, Event::Key(key) if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) || key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c'))
        {
            return Ok(());
        }
        scroll = inspection_scroll(scroll, &event);
        draw_inspection(&title, text, false, scroll)?;
    }
}

/// Paint a read-only view while the event loop continues to consume progress.
pub(in crate::terminal) fn draw_inspection(
    title: &str,
    text: &str,
    sidebar: bool,
    scroll: usize,
) -> io::Result<()> {
    draw_sanitized_inspection(title, &sanitize_inspection_text(text), sidebar, scroll)
}

pub(super) fn draw_sanitized_inspection(
    title: &str,
    text: &str,
    sidebar: bool,
    scroll: usize,
) -> io::Result<()> {
    let (columns, rows) = crate::terminal::size();
    let left = if sidebar { columns / 2 } else { 0 };
    let width = columns.saturating_sub(left + 1) as usize;
    let wrapped = text
        .lines()
        .flat_map(|line| crate::terminal::markdown::wrap_styled(line, "", "", width))
        .collect::<Vec<_>>();
    let body: Vec<_> = wrapped.iter().map(String::as_str).collect();
    let max = body.len().saturating_sub(rows.saturating_sub(2) as usize);
    let skip = if sidebar {
        max.saturating_sub(scroll)
    } else {
        scroll.min(max)
    };
    let mut out = String::from("\x1b7");
    for row in 0..rows {
        let line = if row == 0 {
            title
        } else {
            body.get(skip + row as usize - 1).copied().unwrap_or("")
        };
        out.push_str(&format!(
            "\x1b[{};{}H\x1b[K{}",
            row + 1,
            left + 1,
            clip(line, width)
        ));
    }
    out.push_str("\x1b8");
    write(&out)
}
