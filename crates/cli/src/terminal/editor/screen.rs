use super::*;

#[derive(Default)]
pub(crate) struct Screen {
    pub(super) cursor_row: usize,
    pub(super) height: usize,
    pub(super) previous: Vec<DisplayLine>,
    pub(super) invalidated: bool,
    pub(super) cursor_col: usize,
    /// The prompt follows transcript output and scrolls only when needed instead of
    /// following the cursor. Modals that follow output stay unpinned.
    pub(super) pinned: bool,
    /// A full-screen frame anchored to terminal row 0 instead of following the
    /// cursor, so alternate-screen tabs never jump vertically.
    pub(super) top_anchored: bool,
    /// Screen row of the frame's first line while pinned.
    pub(super) top: Option<u16>,
    /// End of transcript before the composer was pinned below empty screen rows.
    pub(super) transcript_end: Option<usize>,
    /// Only conversation output follows the composer; the startup banner stays at the top.
    pub(super) align_transcript: bool,
}
impl Screen {
    /// A frame pinned to the bottom rows, as the prompt is.
    pub(crate) fn pinned() -> Self {
        Self {
            pinned: true,
            ..Self::default()
        }
    }
    /// A frame anchored to the terminal's top row, for alternate-screen panels.
    pub(crate) fn top_anchored() -> Self {
        Self {
            top_anchored: true,
            ..Self::default()
        }
    }
    pub(crate) fn resized(&mut self, rows: u16) -> io::Result<()> {
        let cursor_y = crate::terminal::cursor_row_or(self.cursor_row as u16);
        self.cursor_row = self.cursor_row.min(cursor_y as usize);
        self.height = self.height.min(rows.max(1) as usize);
        self.invalidated = true;
        Ok(())
    }
    /// The terminal reflowed the frame; its screen row is unknown until the
    /// next draw places it again.
    pub(crate) fn reflow(&mut self) {
        self.invalidated = true;
        self.previous.clear();
        self.top = None;
    }
    /// Whether drawing `line_count` rows will scroll, clear, or shift `self.top`.
    /// Callers clear overlays above the composer only when this is true.
    pub(super) fn will_reposition(&self, line_count: usize, rows: usize) -> bool {
        let rows = rows.max(1);
        let height = line_count.min(rows).max(1);
        let top = rows - height;
        self.invalidated || self.height != height || self.top != Some(top as u16)
    }
    pub(crate) fn draw(&mut self, lines: &[DisplayLine], row: usize, col: usize) -> io::Result<()> {
        // The editor redraws on every poll; an unchanged frame writes nothing.
        if !self.invalidated
            && self.previous == lines
            && self.cursor_row == row
            && self.cursor_col == col
        {
            return Ok(());
        }
        if self.pinned {
            return self.draw_pinned(lines, row, col);
        }
        if self.top_anchored {
            return self.draw_top_anchored(lines, row, col);
        }
        self.cursor_col = col;
        let mut out = crate::terminal_output::stderr_locked();
        // Synchronized output keeps a large repaint from showing half drawn.
        out.write_all(b"\x1b[?2026h")?;
        let result = self.draw_to(&mut out, lines, row, col);
        out.write_all(b"\x1b[?2026l")?;
        out.flush()?;
        result
    }

    pub(super) fn needs_cursor_position(&self) -> bool {
        self.top.is_none()
    }

    pub(super) fn draw_pinned(&mut self, lines: &[DisplayLine], row: usize, col: usize) -> io::Result<()> {
        let rows = crate::terminal::size().1.max(1);
        let cursor_y = match self.top {
            Some(top) => top as usize,
            // Unknown row: start at the bottom, where the prompt usually sits.
            None => crate::terminal::cursor_row_or(rows.saturating_sub(1)) as usize,
        };
        self.cursor_col = col;
        let mut out = crate::terminal_output::stderr_locked();
        out.write_all(b"\x1b[?2026h")?;
        let result = self.draw_pinned_to(&mut out, lines, row, col, rows as usize, cursor_y);
        out.write_all(b"\x1b[?2026l")?;
        out.flush()?;
        result
    }

    /// Draws `lines` at the bottom, keeping short transcripts adjacent. Content above the
    /// frame is scrolled up rather than overwritten, so the transcript (and
    /// the terminal's scrollback) keeps everything said.
    pub(super) fn draw_pinned_to(
        &mut self,
        out: &mut impl Write,
        lines: &[DisplayLine],
        row: usize,
        col: usize,
        rows: usize,
        cursor_y: usize,
    ) -> io::Result<()> {
        let viewport = crate::terminal::prompt_display::viewport(lines.len(), row, rows);
        let dropped = viewport.start;
        let lines = &lines[viewport];
        let row = row
            .saturating_sub(dropped)
            .min(lines.len().saturating_sub(1));
        let height = lines.len().max(1);
        let bottom_limit = rows - height;
        // Rows below the old frame's top belong to the frame. Before the first
        // draw, and after a resize moved it, the cursor shows where it starts.
        let first = self.height == 0;
        let anchor = self
            .top
            .map(|old| old as usize)
            .unwrap_or_else(|| {
                if first {
                    cursor_y
                } else {
                    cursor_y.saturating_sub(row)
                }
            })
            .min(rows - 1);
        let top = bottom_limit;
        if first {
            self.transcript_end = Some(anchor);
        }
        if anchor > top {
            self.transcript_end = self
                .transcript_end
                .map(|end| end.saturating_sub(anchor - top));
        }
        let repaint = self.invalidated || anchor != top || self.height != height;
        let mut frame = Vec::new();
        if first && self.align_transcript && anchor < top {
            // Move the transcript into unused tail rows with the composer, so
            // completion stays one reserved blank row above the input border.
            frame.extend_from_slice(
                crate::terminal::pinned_prompt::scroll_transcript_down(anchor, top - anchor)
                    .as_bytes(),
            );
            self.transcript_end = Some(top);
        }
        if anchor > top {
            // The frame grew: scroll the rows above it into scrollback so the
            // whole frame fits on screen.
            queue!(frame, MoveTo(0, (rows - 1) as u16))?;
            for _ in top..anchor {
                frame.extend_from_slice(b"\r\n");
            }
        } else if self.height > height || first || self.invalidated {
            // The frame shrank: erase the rows above it that it no longer
            // covers. Its own rows, down to the bottom, are overwritten below
            // with their tails erased, never blanked first, so a slow link
            // that splits this write never shows the input box missing.
            let clear_from = if first { top } else { anchor.min(top) };
            for row in clear_from..top {
                queue!(frame, MoveTo(0, row as u16), ResetColor, Clear(ClearType::UntilNewLine))?;
            }
        }
        for (offset, (text, style)) in lines.iter().enumerate() {
            if !repaint && self.previous.get(offset) == Some(&(text.clone(), *style)) {
                continue;
            }
            queue!(frame, MoveTo(0, (top + offset) as u16))?;
            write_display_line(&mut frame, text, *style)?;
        }
        queue!(frame, MoveTo(col as u16, (top + row) as u16))?;
        out.write_all(&frame)?;
        out.flush()?;
        self.cursor_row = row;
        self.height = height;
        self.previous = lines.to_vec();
        self.top = Some(top as u16);
        self.invalidated = false;
        Ok(())
    }

    pub(super) fn draw_to(
        &mut self,
        out: &mut impl Write,
        lines: &[DisplayLine],
        row: usize,
        col: usize,
    ) -> io::Result<()> {
        // Assemble a complete frame before touching the terminal. Repainting must
        // not briefly erase the input/menu or scroll an already allocated region.
        let mut frame = Vec::new();
        let mut current_row = self.cursor_row;
        let height = lines.len().max(self.height).max(1);
        if height > self.height {
            let bottom = self.height.saturating_sub(1);
            move_screen_row(&mut frame, &mut current_row, bottom)?;
            queue!(frame, MoveToColumn(0))?;
            for _ in self.height.max(1)..height {
                write!(frame, "\r\n")?;
                current_row += 1;
            }
        }
        for i in 0..height {
            let next = lines.get(i);
            let previous = self.previous.get(i);
            if !self.invalidated && next == previous {
                continue;
            }
            move_screen_row(&mut frame, &mut current_row, i)?;
            queue!(frame, MoveToColumn(0))?;
            if let Some((text, style)) = next {
                if std::env::var_os("NO_COLOR").is_none() {
                    match style {
                        TextStyle::Colored(color) => queue!(frame, SetForegroundColor(*color))?,
                        TextStyle::Accent => queue!(
                            frame,
                            SetAttribute(Attribute::Bold),
                            SetForegroundColor(crate::terminal::style::accent())
                        )?,
                        TextStyle::Success => {
                            queue!(frame, SetForegroundColor(crate::terminal::style::success()))?
                        }
                        TextStyle::Border => {
                            queue!(frame, SetForegroundColor(crate::terminal::style::border()))?
                        }
                        TextStyle::Plain => queue!(frame, ResetColor)?,
                        TextStyle::Muted => {
                            queue!(frame, SetForegroundColor(crate::terminal::style::muted()))?
                        }
                        TextStyle::Selected => queue!(
                            frame,
                            SetForegroundColor(crate::terminal::style::selected())
                        )?,
                    }
                }
                write!(frame, "{text}")?;
            }
            // Overwrite first, then erase only the old trailing cells. Clearing
            // the whole line before writing causes visible flashes on Windows.
            if matches!(next, Some((_, TextStyle::Accent))) {
                queue!(frame, SetAttribute(Attribute::Reset))?;
            }
            queue!(frame, ResetColor, Clear(ClearType::UntilNewLine))?;
        }
        move_screen_row(&mut frame, &mut current_row, row)?;
        queue!(frame, MoveToColumn(col as u16))?;
        out.write_all(&frame)?;
        out.flush()?;
        self.cursor_row = row;
        self.height = height;
        self.previous = lines.to_vec();
        self.invalidated = false;
        Ok(())
    }

    pub(crate) fn draw_top_anchored(
        &mut self,
        lines: &[DisplayLine],
        row: usize,
        col: usize,
    ) -> io::Result<()> {
        let rows = crate::terminal::size().1.max(1) as usize;
        let mut out = crate::terminal_output::stderr_locked();
        out.write_all(b"\x1b[?2026h")?;
        let result = self.draw_top_anchored_to(&mut out, lines, row, col, rows);
        out.write_all(b"\x1b[?2026l")?;
        out.flush()?;
        result
    }

    /// Draws a top-anchored frame. Line 0 always goes to terminal row 0, rows
    /// beyond `rows` are dropped, and leftover rows from a taller frame are
    /// cleared, so switching tabs cannot scroll the alternate screen.
    pub(crate) fn draw_top_anchored_to(
        &mut self,
        out: &mut impl Write,
        lines: &[DisplayLine],
        row: usize,
        col: usize,
        rows: usize,
    ) -> io::Result<()> {
        let rows = rows.max(1);
        let visible = &lines[..lines.len().min(rows)];
        let mut frame = Vec::new();
        let repaint = self.invalidated;
        for (offset, (text, style)) in visible.iter().enumerate() {
            if !repaint && self.previous.get(offset) == Some(&(text.clone(), *style)) {
                continue;
            }
            queue!(frame, MoveTo(0, offset as u16))?;
            write_display_line(&mut frame, text, *style)?;
        }
        // A shorter tab leaves the previous tab's tail behind; clear it without
        // scrolling so the header stays on row 0.
        if visible.len() < rows && (self.invalidated || self.height > visible.len()) {
            queue!(
                frame,
                MoveTo(0, visible.len() as u16),
                Clear(ClearType::FromCursorDown)
            )?;
        }
        let cursor = row.min(visible.len().saturating_sub(1));
        queue!(frame, MoveTo(col as u16, cursor as u16))?;
        out.write_all(&frame)?;
        out.flush()?;
        // Store the requested row so an unchanged redraw still short-circuits in
        // `draw`, while the terminal cursor stays inside the visible frame.
        self.cursor_row = row;
        self.cursor_col = col;
        self.height = visible.len();
        self.previous = visible.to_vec();
        self.invalidated = false;
        Ok(())
    }
    pub(crate) fn shortcut_popup(
        &mut self,
        context: crate::terminal::shortcuts::Context,
        next: &mut dyn FnMut() -> io::Result<Option<Event>>,
    ) -> io::Result<()> {
        let (cols, rows) = crate::terminal::size();
        // A terminal that does not answer the cursor query still gets the popup.
        let top = if self.top_anchored {
            0
        } else {
            self.top.unwrap_or_else(|| {
                crate::terminal::cursor_position()
                    .map_or(0, |(_, row)| row)
                    .saturating_sub(self.cursor_row as u16)
            })
        };
        let mut background = crate::terminal::scrollback::Scrollback::snapshot().screen(top, rows);
        for (index, (text, _)) in self.previous.iter().enumerate() {
            if let Some(row) = background.get_mut(top as usize + index) {
                *row = clipped(text, cols as usize);
            }
        }
        crate::terminal::shortcuts::show(context, &background, next)?;
        self.invalidated = true;
        Ok(())
    }

    pub(crate) fn suspend(&mut self) -> io::Result<()> {
        let mut out = crate::terminal_output::stderr();
        self.erase(&mut out)?;
        out.flush()
    }

    /// Remove the editor from the screen without echoing a submitted line.
    pub(super) fn clear(&mut self) -> io::Result<()> {
        let mut out = crate::terminal_output::stderr();
        self.erase(&mut out)?;
        out.flush()
    }
    /// Erases the frame, leaving the cursor on its first row.
    pub(super) fn erase(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.top_anchored {
            queue!(out, MoveTo(0, 0), Clear(ClearType::FromCursorDown), ResetColor)?;
            self.previous.clear();
            self.height = 0;
            self.cursor_row = 0;
            return Ok(());
        }
        if self.pinned {
            if let Some(top) = self.top.take() {
                queue!(out, MoveTo(0, top), Clear(ClearType::FromCursorDown))?;
            }
            queue!(out, ResetColor)?;
            self.previous.clear();
            return Ok(());
        }
        queue!(out, MoveToColumn(0))?;
        if self.cursor_row > 0 {
            queue!(out, MoveUp(self.cursor_row as u16))?;
        }
        queue!(out, Clear(ClearType::FromCursorDown), ResetColor)?;
        // A relative picker can reuse this Screen after leaving the alternate screen.
        // The next draw starts at the origin with no rows to diff against.
        self.previous.clear();
        self.height = 0;
        self.cursor_row = 0;
        self.cursor_col = 0;
        Ok(())
    }
    pub(super) fn finish(
        &mut self,
        text: &str,
        _prompt: &str,
        history: &mut crate::terminal::scrollback::Scrollback,
    ) -> io::Result<()> {
        // Clear menu and borders, retaining just submitted input in scrollback.
        let mut out = crate::terminal_output::stderr();
        out.write_all(b"\x1b[?2026h")?;
        self.erase(&mut out)?;
        if let Some(end) = self.transcript_end.take() {
            queue!(out, MoveTo(0, end as u16), Clear(ClearType::FromCursorDown))?;
        }
        if !text.trim().is_empty() {
            crate::terminal::prompt_display::write_recorded(
                &mut out,
                history,
                text,
                crate::terminal::size().0.saturating_sub(1) as usize,
                true,
            )?;
        }
        out.write_all(b"\x1b[?2026l")?;
        out.flush()
    }

    /// A panel borrows the viewport; it isn't a new turn. Keep its command out
    /// of scrollback unless the handler actually prints a result.
    pub(super) fn open_panel(
        &mut self,
        text: &str,
        history: &mut crate::terminal::scrollback::Scrollback,
    ) -> io::Result<()> {
        let bottom = self.transcript_end.or(self.top.map(usize::from)).unwrap_or(0);
        self.finish("", "", history)?;
        history.begin_panel(text, bottom as u16);
        Ok(())
    }

    /// Writes the submitted prompt into the transcript while keeping a single-row
    /// bottom input box in place for the live turn to take over without blinking.
    pub(super) fn finish_handoff(
        &mut self,
        text: &str,
        prompt: &str,
        footer: &[DisplayLine],
        width: usize,
        history: &mut crate::terminal::scrollback::Scrollback,
    ) -> io::Result<()> {
        let (cols, rows) = crate::terminal::size();
        let mut out = crate::terminal_output::stderr_locked();
        if let Some(row) = self.finish_handoff_to(
            &mut out,
            text,
            prompt,
            footer,
            width,
            cols as usize,
            rows as usize,
            history,
        )? {
            crate::terminal::hand_off(row);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_handoff_to(
        &mut self,
        out: &mut impl Write,
        text: &str,
        prompt: &str,
        footer: &[DisplayLine],
        width: usize,
        cols: usize,
        rows: usize,
        history: &mut crate::terminal::scrollback::Scrollback,
    ) -> io::Result<Option<u16>> {
        let mut box_lines = vec![
            ("─".repeat(width), TextStyle::Border),
            (prompt.to_owned(), TextStyle::Plain),
            ("─".repeat(width), TextStyle::Border),
        ];
        box_lines.extend_from_slice(footer);
        let box_height = box_lines.len();
        if !self.pinned || rows < box_height + 1 || text.trim().is_empty() {
            out.write_all(b"\x1b[?2026h")?;
            self.erase(out)?;
            if let Some(end) = self.transcript_end.take() {
                queue!(out, MoveTo(0, end as u16), Clear(ClearType::FromCursorDown))?;
            }
            if !text.trim().is_empty() {
                crate::terminal::prompt_display::write_recorded(out, history, text, width, true)?;
            }
            out.write_all(b"\x1b[?2026l")?;
            out.flush()?;
            return Ok(None);
        }
        let box_top = rows - box_height;
        let old_top = self.top.take().map(|row| row as usize).unwrap_or(box_top);
        let transcript_end = self
            .transcript_end
            .take()
            .unwrap_or(old_top)
            .min(rows.saturating_sub(1));
        let recorded = crate::terminal::prompt_display::recorded_rows_at_width(history, text, width);
        let cols = cols.max(1);
        let written_rows: usize = recorded
            .iter()
            .map(|row| crate::terminal::scrollback::screen_rows(row, cols))
            .sum();
        let mut frame = Vec::new();
        frame.extend_from_slice(b"\x1b[?2026h\x1b[?25l");
        if written_rows > box_top {
            queue!(
                frame,
                MoveTo(0, old_top.min(rows - 1) as u16),
                Clear(ClearType::FromCursorDown),
                MoveTo(0, transcript_end as u16),
                Clear(ClearType::FromCursorDown)
            )?;
            for row in &recorded {
                write!(frame, "{row}\r\n")?;
            }
            frame.extend_from_slice(b"\x1b[?25h\x1b[?2026l");
            out.write_all(&frame)?;
            out.flush()?;
            self.previous.clear();
            self.height = 0;
            return Ok(None);
        }
        let scroll = (transcript_end + written_rows).saturating_sub(box_top);
        let write_start = if scroll > 0 {
            // The old composer stays on screen while the transcript scrolls:
            // it sits below the transcript, so it moves up by fewer rows than
            // separate it from the top and never enters scrollback. Blanking
            // it first would show the box missing over a slow link.
            // Each scroll puts the box straight back on its rows, bottom row
            // first; the rows it moved through are overwritten below.
            for _ in 0..scroll {
                queue!(frame, MoveTo(0, (rows - 1) as u16))?;
                frame.extend_from_slice(b"\r\n");
                for (offset, (line, style)) in box_lines.iter().enumerate().rev() {
                    queue!(frame, MoveTo(0, (box_top + offset) as u16))?;
                    write_display_line(&mut frame, line, *style)?;
                }
            }
            transcript_end.saturating_sub(scroll)
        } else {
            transcript_end
        };
        let mut row_cursor = write_start;
        for row in &recorded {
            queue!(frame, MoveTo(0, row_cursor as u16))?;
            write!(frame, "{row}")?;
            queue!(frame, ResetColor, Clear(ClearType::UntilNewLine))?;
            row_cursor += crate::terminal::scrollback::screen_rows(row, cols);
        }
        let new_end = row_cursor.min(box_top);
        let clear_start = if scroll > 0 {
            new_end
        } else {
            old_top.max(new_end)
        };
        for row in clear_start..box_top {
            queue!(
                frame,
                MoveTo(0, row as u16),
                ResetColor,
                Clear(ClearType::UntilNewLine)
            )?;
        }
        for (offset, (line, style)) in box_lines.iter().enumerate() {
            queue!(frame, MoveTo(0, (box_top + offset) as u16))?;
            write_display_line(&mut frame, line, *style)?;
        }
        let prompt_col = UnicodeWidthStr::width(prompt).min(width);
        queue!(frame, MoveTo(prompt_col as u16, (box_top + 1) as u16))?;
        frame.extend_from_slice(b"\x1b[?25h\x1b[?2026l");
        out.write_all(&frame)?;
        out.flush()?;
        self.previous.clear();
        self.height = 0;
        Ok(Some(new_end as u16))
    }
}

pub(super) fn opens_panel(text: &str) -> bool {
    let command = crate::command_catalog::canonical(text.trim());
    crate::terminal::picker::is_panel_command(command) || matches!(
        command,
        "/config" | "/cost" | "/usage" | "/status"
            | "/skills" | "/plugins" | "/tools" | "tools" | ".tools" | "/provider"
            | "/agents" | "/subagents" | "/mode" | "/orchestration" | "/vault" | "/otp" | "/alias" | "/skill-doctor"
            | "/db-config" | "/ssh-config"
            | "/experience-doctor" | "/doctor skill" | "/doctor experience"
            | "/" | "/help" | "help" | ".help" | ":h"
    )
}

pub(super) fn should_handoff_submit(text: &str) -> bool {
    !matches!(
        text.trim(),
        "/exit" | "/quit" | "exit" | "quit" | ".exit" | ":q"
    )
}

pub(super) fn write_display_line(out: &mut impl Write, text: &str, style: TextStyle) -> io::Result<()> {
    if std::env::var_os("NO_COLOR").is_none() {
        match style {
            TextStyle::Colored(color) => queue!(out, SetForegroundColor(color))?,
            TextStyle::Accent => queue!(
                out,
                SetAttribute(Attribute::Bold),
                SetForegroundColor(crate::terminal::style::accent())
            )?,
            TextStyle::Success => queue!(out, SetForegroundColor(crate::terminal::style::success()))?,
            TextStyle::Border => queue!(out, SetForegroundColor(crate::terminal::style::border()))?,
            TextStyle::Plain => queue!(out, ResetColor)?,
            TextStyle::Muted => queue!(out, SetForegroundColor(crate::terminal::style::muted()))?,
            TextStyle::Selected => {
                queue!(out, SetForegroundColor(crate::terminal::style::selected()))?
            }
        }
    }
    write!(out, "{text}")?;
    // Overwrite first, then erase only the old trailing cells.
    if matches!(style, TextStyle::Accent) {
        queue!(out, SetAttribute(Attribute::Reset))?;
    }
    queue!(out, ResetColor, Clear(ClearType::UntilNewLine))
}
