use super::*;

#[derive(Default)]
pub(super) struct CommandOverlay {
    pub(super) previous: Vec<DisplayLine>,
    pub(super) saved: Vec<String>,
    pub(super) top: usize,
}
impl CommandOverlay {
    pub(super) fn clear_to(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.draw_to(out, &[], 0, &[])
    }

    /// Drops cached screen state after another full-screen repaint replaced
    /// the overlay rows directly.
    pub(super) fn discard(&mut self) {
        self.previous.clear();
        self.saved.clear();
        self.top = 0;
    }

    pub(super) fn draw_to(
        &mut self,
        out: &mut impl Write,
        menu: &[DisplayLine],
        bottom: usize,
        background: &[String],
    ) -> io::Result<()> {
        let shown = menu.len().min(bottom);
        let menu = &menu[..shown];
        let top = bottom.saturating_sub(shown);
        if self.previous == menu && (menu.is_empty() || self.top == top) {
            return Ok(());
        }
        let old_top = self.top;
        let old_end = old_top + self.saved.len();
        let new_end = top + shown;
        let mut frame = Vec::new();
        frame.extend_from_slice(b"\x1b[?2026h\x1b[?25l\x1b7");
        // Only restore rows exposed when the overlay shrinks or moves.
        // Repainting the background beneath rows that stay covered flashes
        // underlying transcript rules on terminals without sync output.
        for (index, text) in self.saved.iter().enumerate() {
            let row = old_top + index;
            if row < top || row >= new_end {
                write!(frame, "\x1b[{};1H\x1b[0m{}\x1b[K", row + 1, text)?;
            }
        }
        let next_saved: Vec<String> = (top..new_end)
            .map(|row| {
                if row >= old_top && row < old_end {
                    self.saved[row - old_top].clone()
                } else {
                    background.get(row).cloned().unwrap_or_default()
                }
            })
            .collect();
        let no_color = std::env::var_os("NO_COLOR").is_some();
        for (index, (text, style)) in menu.iter().enumerate() {
            let row = top + index;
            if row >= old_top
                && row < old_end
                && self.previous.get(row - old_top) == Some(&(text.clone(), *style))
            {
                continue;
            }
            let color = match style {
                TextStyle::Selected => crate::terminal::style::selected(),
                _ => crate::terminal::style::muted(),
            };
            write!(frame, "\x1b[{};1H\x1b[0m", row + 1)?;
            if !no_color {
                queue!(frame, SetForegroundColor(color))?;
            }
            write!(frame, "{text}\x1b[0m\x1b[K")?;
        }
        frame.extend_from_slice(b"\x1b8\x1b[?25h\x1b[?2026l");
        out.write_all(&frame)?;
        out.flush()?;
        self.saved = next_saved;
        self.top = top;
        self.previous = menu.to_vec();
        Ok(())
    }
}

/// Keys that only update the draft or slash-menu selection in place, without
/// scrolling, switching views, opening modals, or submitting the prompt.
pub(super) fn keeps_overlay_in_place(
    key: crossterm::event::KeyEvent,
    buffer_empty: bool,
    has_items: bool,
    matches_selected_command: bool,
    history_active: bool,
    compact_mode: bool,
) -> bool {
    if history_active && !compact_mode {
        return false;
    }
    if crate::terminal::scrollback::compact_key(key)
        || crate::terminal::transcript_pager::HistoryView::is_navigation(key)
        || crate::keybindings::is_cycle_permission(key)
    {
        return false;
    }
    if key.modifiers.contains(KeyModifiers::ALT) {
        return false;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return matches!(
            key.code,
            KeyCode::Char('a' | 'e' | 'u' | 'k' | 'y' | '_' | '7' | '/' | '-')
        );
    }
    match key.code {
        KeyCode::Char('?') if buffer_empty => false,
        KeyCode::Char(_) => true,
        KeyCode::Backspace
        | KeyCode::Delete
        | KeyCode::Left
        | KeyCode::Right
        | KeyCode::Home
        | KeyCode::End => !buffer_empty,
        KeyCode::Up | KeyCode::Down => has_items || !buffer_empty,
        KeyCode::Tab => !key.modifiers.contains(KeyModifiers::SHIFT),
        KeyCode::Esc => has_items || !buffer_empty,
        KeyCode::Enter => {
            !key.modifiers.contains(KeyModifiers::SHIFT) && has_items && !matches_selected_command
        }
        _ => false,
    }
}

pub(super) fn repaint_main_viewport_to(
    out: &mut impl Write,
    above: &crate::terminal::scrollback::Scrollback,
    screen: &mut Screen,
    composer_lines: usize,
    cols: u16,
    rows: u16,
) -> io::Result<bool> {
    if crate::terminal::scrollback::compact() || above.is_empty() {
        return Ok(false);
    }
    let origin = screen
        .top
        .unwrap_or_else(|| rows.saturating_sub(composer_lines.min(rows as usize) as u16));
    let limit = screen
        .transcript_end
        .unwrap_or(origin as usize)
        .min(rows as usize) as u16;
    let bottom = above.repaint_bottom(limit, cols);
    if bottom == 0 {
        return Ok(false);
    }
    let frame = above.repaint(bottom, rows, cols);
    out.write_all(b"\x1b[?2026h\x1b[?25l")?;
    out.write_all(frame.as_bytes())?;
    out.write_all(b"\x1b[?25h\x1b[?2026l")?;
    out.flush()?;
    // repaint() leaves the cursor at the transcript end, even if a resize
    // invalidated the old frame while history was open.
    screen.top = Some(bottom);
    screen.transcript_end = Some(bottom.into());
    screen.invalidated = true;
    Ok(true)
}

pub(super) fn repaint_main_viewport(
    above: &crate::terminal::scrollback::Scrollback,
    screen: &mut Screen,
    composer_lines: usize,
    cols: u16,
    rows: u16,
) -> io::Result<()> {
    let mut out = crate::terminal_output::stderr_locked();
    let _ = repaint_main_viewport_to(&mut out, above, screen, composer_lines, cols, rows)?;
    Ok(())
}
