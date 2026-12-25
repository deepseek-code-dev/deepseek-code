use super::*;

#[derive(Default)]
pub(super) struct Frame {
    pub(super) pinned: crate::terminal::pinned_prompt::PinnedPrompt,
    pub(super) lines: Vec<String>,
    /// Frame row of the cursor: the input line, or the selected menu option.
    pub(super) input_row: usize,
    pub(super) cursor_column: usize,
    pub(super) size: (u16, u16),
    pub(super) panel_toggle: Option<crate::terminal::input::editor::HitTarget>,
    pub(super) panel_height: usize,
    pub(super) panel_viewport: usize,
    /// Output that must precede the next frame, such as clearing the rows
    /// below a toggled tool result.
    pub(super) pending: String,
    /// Transcript lines not written yet, with their screen rows. They go out
    /// with the next frame in one write, so the terminal never shows a blank
    /// frame.
    pub(super) logs: Vec<(String, usize)>,
    /// Screen row of the frame's first line; the transcript ends right above.
    pub(super) top: Option<u16>,
    /// True when taking over a bottom input box left by the idle editor so the
    /// first live frame overwrites it in place without a full clear-down.
    pub(super) handed_off: bool,
    /// Blank rows between the live content and the status line. The content
    /// stays right below the transcript, where its finished form is written,
    /// while the input box keeps the bottom rows.
    pub(super) padding: usize,
    /// Screen row of the bottom-right content corner, just above the input box.
    pub(super) content_bottom: Option<u16>,
    /// Whether the frame ends with the input box, rather than a menu question.
    pub(super) input_box: bool,
    /// Rows of the input text in the current frame.
    pub(super) box_height: usize,
    /// Whether the turn's first frame has moved a short transcript down onto it.
    pub(super) aligned: bool,
    pub(super) shell_rows: ShellRows,
    /// Lines logged above the frame, for clicks on tool results.
    pub(super) scrollback: crate::terminal::scrollback::Scrollback,
    pub(super) logged: Vec<(Option<usize>, String)>,
    pub(super) completed_calls: std::collections::HashSet<String>,
    pub(super) tool_blocks: std::collections::HashMap<String, usize>,
    pub(super) history_view: crate::terminal::transcript_pager::HistoryView,
    pub(super) composer_height: usize,
}
impl Frame {
    pub(super) fn default_detailed_log(
        &self,
        state: &State,
        width: usize,
        color: bool,
        running: &std::collections::HashSet<&str>,
    ) -> Vec<String> {
        let mut logged = self
            .logged
            .iter()
            .map(|(_, text)| text.clone())
            .collect::<Vec<_>>();
        for (id, title, body) in &state.detail_entries {
            if logged
                .last()
                .is_some_and(|row| !crate::terminal::markdown::plain_rendered(row).trim().is_empty())
            {
                logged.push(String::new());
            }
            logged.push(change_view::render(
                &detail_heading(running, id, title),
                width,
                color,
            ));
            logged.extend(body.lines().map(|line| {
                change_view::render(&change_view::body(&format!("  {line}")), width, color)
            }));
        }
        if !state.markdown.preview(&state.partial, width).is_empty() {
            if logged
                .last()
                .is_some_and(|row| !crate::terminal::markdown::plain_rendered(row).trim().is_empty())
            {
                logged.push(String::new());
            }
            logged.extend(streamed_rows(state, width, usize::MAX));
        }
        logged.extend(
            state
                .notices
                .iter()
                .flat_map(|text| text.lines().map(str::to_owned)),
        );
        logged
    }
    pub(super) fn detailed_log(&self, state: &State, width: usize, color: bool) -> Vec<String> {
        let running = state.running.iter().map(|call| call.id.as_str()).collect();
        if !crate::terminal::presentation::current().compact {
            return self.default_detailed_log(state, width, color, &running);
        }
        let mut logged = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (block, text) in &self.logged {
            match block {
                Some(id) if seen.insert(*id) => {
                    logged.extend(self.scrollback.detail_block(*id, width, color))
                }
                Some(_) => {}
                None => logged.push(text.clone()),
            }
        }
        for (id, title, body) in &state.detail_entries {
            if self.completed_calls.contains(id) || self.tool_blocks.contains_key(id) {
                continue;
            }
            if logged
                .last()
                .is_some_and(|row| !crate::terminal::markdown::plain_rendered(row).trim().is_empty())
            {
                logged.push(String::new());
            }
            if let Some(snapshot) = inspected_command(state, id) {
                for line in snapshot.lines() {
                    logged.extend(crate::terminal::markdown::wrap_styled(line, "", "", width));
                }
                continue;
            }
            let mut lines = vec![detail_heading(&running, id, title)];
            lines.extend(
                body.lines()
                    .map(|line| change_view::body(&format!("  {line}"))),
            );
            logged.extend(crate::terminal::transcript_pager::styled_rows(&lines, width, color));
        }
        if !state.markdown.preview(&state.partial, width).is_empty() {
            if logged.last().is_some_and(|row| !crate::terminal::markdown::plain_rendered(row).trim().is_empty()) { logged.push(String::new()); }
            logged.extend(streamed_rows(state, width, usize::MAX));
        }
        logged.extend(
            state
                .notices
                .iter()
                .flat_map(|text| text.lines().map(str::to_owned)),
        );
        logged
    }

    pub(super) fn drag_selection(
        &mut self,
        state: &mut State,
        selection: &mut crate::terminal::mouse_selection::Selection,
        mouse: crossterm::event::MouseEvent,
        up: bool,
    ) -> io::Result<bool> {
        let page = (self.size.1 as usize).saturating_sub(self.composer_height);
        if page == 0 {
            return Ok(false);
        }
        if !selection.document() {
            self.refresh_history(state, self.size.0.saturating_sub(1) as usize, self.size.1);
            let Some(top) = selection.promote(
                self.history_view.document_rows(),
                page,
                self.history_view.header_rows(page),
            ) else {
                return Ok(false);
            };
            self.history_view.open_at(top)?;
        }
        self.history_view.drag_scroll(up, page);
        self.draw(state)?;
        selection.scroll_to(
            self.history_view.top(),
            page,
            self.history_view.header_rows(page),
            mouse,
        )?;
        Ok(true)
    }

    // MCP starts write the input to scrollback. Reuse it as a live header
    // only if no other transcript block has since taken its place.
    pub(super) fn first_running_header_logged(&self, state: &State) -> bool {
        state.running.first()
            .and_then(|call| self.tool_blocks.get(&call.id))
            .is_some_and(|&block| Some(block) == self.scrollback.last_block())
    }

    /// The rows on screen, for a popup to put back when it closes.
    pub(super) fn covered_rows(&self) -> Vec<String> {
        if self.history_view.active() {
            let start = self.lines.len().saturating_sub(self.composer_height);
            return self.history_view.screen_rows(self.size.1 as usize, &self.lines[start..]);
        }
        let origin = self.top.unwrap_or(0);
        let mut background = self.scrollback.screen(origin, self.size.1);
        for (index, text) in self.lines.iter().enumerate() {
            if let Some(row) = background.get_mut(origin as usize + index) {
                *row = text.clone();
            }
        }
        background
    }

    pub(super) fn refresh_history(&mut self, state: &State, width: usize, height: u16) {
        self.history_view.set_pinned(&self.pinned.text, width);
        let page = (height as usize).saturating_sub(self.composer_height);
        self.history_view.refresh(&[], &self.scrollback.presentation(), width, page);
        self.history_view.set_messages(self.scrollback.message_count());
        if !state.queued.is_empty() {
            for text in &state.queued {
                self.history_view.append(
                    &format!("\n\n{} {}\n\n\n", crate::terminal::prompt_glyph(), text),
                    width,
                );
            }
        }
        let preview = streamed_rows(state, width, usize::MAX);
        if !preview.is_empty() {
            self.history_view.append(&preview.join("\n"), width);
        } else if let Some(group) = &state.group {
            for line in group_lines(group, width) {
                self.history_view.append(&line, width);
            }
        }
        let adjacent = self.first_running_header_logged(state)
            && state.queued.is_empty()
            && preview.is_empty()
            && state.group.is_none();
        // The compact transcript opens at its tail. Give the running calls only
        // the rows that stay visible, so gaps and hints never push a header off
        // the top while its status remains; whole calls are omitted if needed.
        // The height comes from the caller: the live frame's own size is still
        // (0, 0) on the first compact frame, before `place` has run.
        let room = if crate::terminal::scrollback::compact() && state.inspected_shell.is_none() {
            let trailing = state
                .notices
                .iter()
                .map(|notice| {
                    1 + notice
                        .lines()
                        .map(|line| crate::terminal::markdown::wrap_styled(line, "", "", width.max(1)).len())
                        .sum::<usize>()
                })
                .sum::<usize>()
                + usize::from(adjacent);
            page.saturating_sub(self.history_view.header_rows(page))
                .saturating_sub(trailing)
        } else {
            usize::MAX
        };
        let color = std::env::var_os("NO_COLOR").is_none();
        let (mut running, mut hits) =
            running_lines(state, width, content_budget(height), color, room, adjacent);
        blink_markers(&mut running, state.frame);
        if !running.is_empty() {
            if !adjacent {
                self.history_view.append("", width);
            }
            let start = self.history_view.append_rendered(running);
            hits.shift(start, 0);
        }
        self.shell_rows = hits;
        for notice in &state.notices {
            self.history_view.append(&format!("\n{notice}\n"), width);
        }
        self.history_view.clamp_top();
    }

    pub(super) fn history_key(
        &mut self,
        state: &State,
        key: crossterm::event::KeyEvent,
        reader: &mut crate::terminal::paste_input::Reader,
    ) -> io::Result<bool> {
        if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            && (state.details.expanded || !state.menu().is_empty())
        {
            return Ok(false);
        }
        if !crate::terminal::transcript_pager::HistoryView::is_navigation(key) {
            return Ok(false);
        }
        let size = crate::terminal::size();
        let was_active = self.history_view.active();
        self.refresh_history(state, size.0.saturating_sub(1) as usize, size.1);
        self.history_view.navigate_buffered(
            key,
            (size.1 as usize).saturating_sub(self.composer_height),
            reader,
            &state.bindings,
        )?;
        if was_active && !self.history_view.active() {
            let top = self.top.unwrap_or(0);
            self.pending = self.scrollback.repaint(top, size.1, size.0);
            self.lines.clear();
        }
        Ok(true)
    }

    /// Scroll only the transcript, even on terminals that ignore synchronized
    /// output. Keep the upper margin at row one and use LF for native history.
    /// Reset the margins before drawing the live frame or returning to idle.
    pub(super) fn write_logs(&mut self, out: &mut String, rows: usize, reserve: usize) {
        let Some(top) = self.top else { return };
        let mut row = usize::from(top).min(rows);
        let limit = rows.saturating_sub(reserve);
        let bottom = row + self.logs.iter().map(|(_, height)| height).sum::<usize>();
        if bottom > limit && self.pinned.height > 0 && !self.scrollback.has_welcome() {
            // The scrollback already includes the queued lines. Restore what
            // was under the overlay *before* those lines enter the viewport.
            let height = self.pinned.height.min(row);
            let bg = self
                .scrollback
                .screen(bottom.min(u16::MAX as usize) as u16, height as u16);
            for (index, text) in bg.iter().enumerate() {
                out.push_str(&format!("\x1b[{};1H\x1b[0m{text}\x1b[K", index + 1));
            }
        }
        // A growing live frame first needs room below the old transcript.
        if row > limit {
            if row > 1 {
                out.push_str(&format!("\x1b[1;{row}r\x1b[{row};1H"));
                out.push_str(&"\r\n".repeat(row - limit));
                out.push_str("\x1b[r");
            }
            row = limit;
        }
        self.top = Some(bottom.min(limit) as u16);
        if limit <= 1 {
            // A one-row DECSTBM region is invalid and would scroll the whole
            // screen. Show the last row; history retains the complete log.
            if let (1, Some((text, _))) = (limit, self.logs.last()) {
                let last = text.rsplit("\r\n").next().unwrap_or_default();
                let width = crate::terminal::size().0.max(1) as usize;
                let line = crate::terminal::markdown::wrap_styled(last, "", "", width)
                    .pop()
                    .unwrap_or_default();
                out.push_str(&format!("\x1b[1;1H{line}\x1b[K"));
            }
            self.logs.clear();
            return;
        }
        let scroll = bottom > limit && !self.logs.is_empty() && reserve > 0;
        if scroll {
            out.push_str(&format!("\x1b[1;{limit}r"));
        }
        for (text, height) in self.logs.drain(..) {
            if row == limit {
                out.push_str(&format!("\x1b[{limit};1H\r\n"));
            } else {
                out.push_str(&format!("\x1b[{};1H", row + 1));
            }
            out.push_str(&text.replace("\r\n", "\x1b[K\r\n"));
            out.push_str("\x1b[K");
            row = (row + height).min(limit);
        }
        if scroll {
            out.push_str("\x1b[r");
        }
    }
    /// Writes anything queued and removes the frame from the screen.
    pub(super) fn clear(&mut self) -> io::Result<()> {
        self.history_view.close()?;
        let rows = (crate::terminal::size().1 as usize).max(1);
        let mut out = std::mem::take(&mut self.pending);
        if self.top.is_none() && !self.logs.is_empty() {
            self.top = Some(crate::terminal::cursor_position().map_or(0, |(_, row)| row));
        }
        self.write_logs(&mut out, rows, 0);
        if let (Some(top), false) = (
            self.top.filter(|&top| usize::from(top) < rows),
            self.lines.is_empty(),
        ) {
            out.push_str(&format!("\x1b[{};1H\x1b[J", top + 1));
        }
        self.lines.clear();
        if out.is_empty() {
            return Ok(());
        }
        write(&out)
    }
    /// Ends the turn in the idle prompt's layout: the closing lines join the
    /// transcript and the input box stays on its rows, so the prompt that
    /// follows takes over without the box moving or blinking.
    pub(super) fn hand_off(&mut self) -> io::Result<()> {
        // A reader scrolled up keeps the place; the next prompt reopens it.
        let restore_box = self.history_view.active();
        self.history_view.park()?;
        let rows = (crate::terminal::size().1 as usize).max(1);
        match self.hand_off_output(rows, restore_box) {
            Some((out, row)) => {
                write(&out)?;
                crate::terminal::hand_off(row);
                Ok(())
            }
            None => self.clear(),
        }
    }
    /// The hand-off output and the row the prompt continues on.
    pub(super) fn hand_off_output(&mut self, rows: usize, restore_box: bool) -> Option<(String, u16)> {
        let box_height = self
            .box_height
            .max(crate::terminal::prompt_display::SINGLE_LINE_BOX_ROWS);
        if !self.input_box
            || self.lines.len() < box_height
            || self.top.is_none()
            || rows < box_height + 4
        {
            return None;
        }
        let mut out = std::mem::take(&mut self.pending);
        // The prompt writes a separator row only when the transcript does not
        // already end with a blank row, plus its own reserved blank row above the box.
        let height = usize::from(self.scrollback.needs_separator()) + 1 + box_height;
        self.write_logs(&mut out, rows, height);
        let top = self.top.unwrap_or(0) as usize;
        if restore_box {
            // The composer was last drawn on the alternate screen.
            for (offset, line) in self.lines.iter().rev().take(box_height).enumerate() {
                out.push_str(&format!("\x1b[{};1H{line}\x1b[K", rows - offset));
            }
        }
        for row in top..rows - box_height {
            out.push_str(&format!("\x1b[{};1H\x1b[K", row + 1));
        }
        out.push_str(&format!("\x1b[{};1H\x1b[?25h", top + 1));
        self.lines.clear();
        self.top = None;
        Some((format!("\x1b[?2026h\x1b[?25l{out}\x1b[?2026l"), top as u16))
    }
    /// Queues a plain line above the frame; the next draw writes both.
    pub(super) fn log(&mut self, text: &str) -> io::Result<()> {
        self.log_line(terminal_text(text), None);
        Ok(())
    }
    /// Like `log` for lines that already carry trusted style escapes.
    pub(super) fn log_rendered(&mut self, line: &str) {
        self.log_line(line.to_owned(), None);
    }
    pub(super) fn log_line(&mut self, text: String, block: Option<usize>) {
        self.logged.push((block, text.clone()));
        if block.is_none() {
            let width = crate::terminal::size().0.saturating_sub(1) as usize;
            for line in text.split("\r\n") {
                for row in self.scrollback.push_flow(line, "", "", width) {
                    self.logs.push((row, 1));
                }
            }
        } else {
            let height = self.scrollback.push(text.clone(), block);
            self.logs.push((text, height));
        }
    }
    pub(super) fn separate_block(&mut self) {
        if self.scrollback.needs_separator() { self.log_rendered(""); }
    }
    /// Logs a tool result that a click expands and collapses.
    pub(super) fn log_block(&mut self, short: Vec<change_view::Line>, full: Vec<change_view::Line>) -> usize {
        self.separate_block();
        let (block, lines) = self.scrollback.block(short, full);
        for line in lines {
            self.log_line(line, Some(block));
        }
        block
    }

    pub(super) fn start_call(&mut self, state: &mut State, id: String, header: change_view::Line, shell: bool) {
        // Commit earlier text and reasoning before showing the call below them.
        finish_text(state, self);
        if state.running.iter().any(|call| call.id == id) {
            return;
        }
        // Code disclosures already have a live row, even for tools without
        // shell controls. Don't log a second copy of their input in compact mode.
        if crate::terminal::presentation::current().compact
            && !shell
            && !state.shell_commands.contains_key(&id)
        {
            let short = change_view::disclosure_header(header.clone(), change_view::EXPAND_HINT);
            let mut full = vec![header.clone()];
            if let Some((_, _, input)) = state.detail_entries.iter().find(|entry| entry.0 == id) {
                full.extend(
                    input
                        .lines()
                        .map(|line| change_view::tool_output(line, false, false)),
                );
            }
            full.push(change_view::running(""));
            full.push(change_view::muted(crate::terminal::tool_view::COLLAPSE_HINT));
            let block = self.log_block(vec![short], full);
            self.scrollback.bind_call(block, &id);
            self.tool_blocks.insert(id.clone(), block);
        } else if crate::terminal::tool_view::is_mcp_header(&header) {
            let block = self.log_block(vec![header.clone()], vec![header.clone()]);
            self.tool_blocks.insert(id.clone(), block);
        }
        let execution = if shell
            && state
                .detail_entries
                .iter()
                .rev()
                .any(|(key, name, _)| key == &id && name == "Bash")
        {
            Execution::Queued
        } else {
            Execution::Running(Instant::now())
        };
        state.running.push(Running {
            id,
            header,
            execution,
            shell,
        });
        state.set_phase(Phase::Executing);
    }

    pub(super) fn finish_call(
        &mut self,
        state: &mut State,
        id: &str,
        name: &str,
        failed: bool,
        short: Vec<change_view::Line>,
        full: Option<Vec<change_view::Line>>,
    ) -> io::Result<()> {
        self.completed_calls.insert(id.to_owned());
        state.end_call(id);
        flush_notices(state, self)?;
        finish_text(state, self);
        if !short.is_empty() {
            let full = full.unwrap_or_else(|| short.clone());
            let block = self.finish_tool_block(id, short, full);
            self.scrollback.bind_call(block, id);
            self.scrollback.bind_tool(block, name, failed);
        }
        Ok(())
    }

    pub(super) fn finish_tool_block(
        &mut self,
        id: &str,
        short: Vec<change_view::Line>,
        full: Vec<change_view::Line>,
    ) -> usize {
        if let Some(block) = self.tool_blocks.remove(id) {
            let queued: usize = self.logs.iter().map(|(_, height)| height).sum();
            let bottom = self
                .top
                .unwrap_or(0)
                .saturating_add(queued.min(u16::MAX as usize) as u16);
            if let Some((start, lines)) =
                self.scrollback
                    .replace_block(block, short.clone(), full.clone(), bottom)
            {
                if !crate::terminal::presentation::current().compact {
                    self.logged = self
                        .scrollback
                        .all()
                        .into_iter()
                        .map(|row| (None, row))
                        .collect();
                }
                // A fast call can finish before its pending header is painted. Keep
                // queued rows preceding it, including other calls completed this tick.
                if start >= self.top.unwrap_or(0) {
                    let mut prefix = usize::from(start - self.top.unwrap_or(0));
                    let keep = self
                        .logs
                        .iter()
                        .take_while(|(_, height)| {
                            if *height > prefix {
                                return false;
                            }
                            prefix -= *height;
                            true
                        })
                        .count();
                    self.logs.truncate(keep);
                    self.logs.extend(lines);
                    return block;
                }
                self.logs.clear();
                self.top = Some(start);
                self.logs.extend(lines);
                return block;
            }
        }
        self.log_block(short, full)
    }
    /// Switches a clicked tool result between its short and full form and
    /// redraws everything below it, the frame included.
    pub(super) fn toggle_block(&mut self, row: u16) -> bool {
        let Some((start, lines)) = self.top.and_then(|top| self.scrollback.toggle(top, row)) else {
            return false;
        };
        self.logs.clear();
        self.top = Some(start);
        for line in lines {
            let text = line.text.clone();
            let height = self.scrollback.push_logged(line);
            self.logs.push((text, height));
        }
        true
    }
    /// Places the frame right below the transcript and pads it to the bottom
    /// row: blank rows go between the content and the status line. Returns
    /// the output, or `None` when the screen already shows this frame.
    pub(super) fn place(
        &mut self,
        mut lines: Vec<String>,
        content_rows: usize,
        mut input_row: usize,
        cursor_column: usize,
        size: (u16, u16),
        cursor_y: &mut dyn FnMut() -> usize,
    ) -> Option<String> {
        let rows = (size.1 as usize).max(1);
        let mut out = std::mem::take(&mut self.pending);
        let handed_off = std::mem::take(&mut self.handed_off);
        if self.top.is_none() || self.size != size {
            // The first frame, a terminal reflow after a resize, or a
            // full-screen view in between: the cursor shows where we are.
            if self.size != (0, 0) && self.size != size {
                // Recompute hit targets without discarding conversation history.
                self.scrollback.reflow(size.0 as usize);
            }
            if handed_off && self.size == (0, 0) {
                let top = self.top.unwrap_or(0).min(rows.saturating_sub(1) as u16) as usize;
                // The retained idle box stays below the scrolling region.
                self.top = Some(top as u16);
                self.lines.clear();
            } else {
                let cursor_y = cursor_y();
                let top = if self.lines.is_empty() { cursor_y } else { cursor_y.saturating_sub(self.input_row) };
                let top = top.min(rows - 1);
                out.push_str(&format!("\x1b[{};1H\x1b[J", top + 1));
                self.top = Some(top as u16);
                self.lines.clear();
            }
        }
        self.write_logs(&mut out, rows, lines.len());
        let mut top = self.top.unwrap_or(0) as usize;
        let mut repaint = self.lines.is_empty();
        let mut padding = rows - top - lines.len().min(rows - top);
        if !std::mem::replace(&mut self.aligned, true) {
            // The turn's first frame: a short transcript moves down onto it,
            // as the idle prompt keeps it, so the turn ends without moving it.
            let scroll = crate::terminal::pinned_prompt::scroll_transcript_down(top, padding);
            if !scroll.is_empty() {
                out.push_str(&scroll);
                top += padding;
                padding = 0;
                repaint = true;
            }
        }
        lines.splice(content_rows..content_rows, std::iter::repeat_n(String::new(), padding));
        input_row += padding;
        self.content_bottom =
            (padding > 0).then_some((top + content_rows + padding - 1) as u16);
        // Both frames end at the bottom of the screen. Compare physical rows,
        // not offsets from a transcript that may have grown or shrunk.
        let mut previous = self.lines.iter().rev();
        for (index, line) in lines.iter().enumerate().rev() {
            if !repaint && previous.next() == Some(line) {
                continue;
            }
            out.push_str(&format!("\x1b[{};1H{line}\x1b[K", top + index + 1));
        }
        self.size = size;
        self.scrollback.update_welcome(top);
        if out.is_empty() && self.input_row == input_row && self.cursor_column == cursor_column {
            return None;
        }
        out.push_str(&format!("\x1b[{};{}H\x1b[?25h", top + input_row + 1, cursor_column + 1));
        self.lines = lines;
        self.top = Some(top as u16);
        self.padding = padding;
        self.input_row = input_row;
        self.cursor_column = cursor_column;
        Some(format!("\x1b[?25l{out}"))
    }
    pub(super) fn draw(&mut self, state: &mut State) -> io::Result<()> {
        self.draw_at(state, crate::terminal::size())
    }

    pub(super) fn draw_at(&mut self, state: &mut State, size: (u16, u16)) -> io::Result<()> {
        let width = (size.0 as usize).saturating_sub(1).max(4);
        let color = std::env::var_os("NO_COLOR").is_none();
        let prompt = if state.answer.is_some() { "Answer \u{203a} ".to_owned() } else { format!("{} ", crate::terminal::prompt_glyph()) };
        let prompt_width = prompt.chars().count();
        let queued_placeholder = state.draft.chars.is_empty() && !state.queued.is_empty() && state.answer.is_none();
        let (draft_rows, draft_cursor_row, draft_column) = if queued_placeholder {
            (vec![format!("{prompt}\x1b[2mPress up to edit queued messages\x1b[0m")], 0, prompt_width)
        } else {
            let (rows, row, column) = input_rows(&state.draft, &prompt, width);
            (if rows.is_empty() { vec![prompt.clone()] } else { rows }, row, column)
        };
        let draft_height = draft_rows.len();
        let (status, hints) = if let Some(work) = state.context_work() {
            let room = (size.1 as usize).saturating_sub(8 + draft_height).clamp(1, 5);
            (
                work.status(spinner_glyph(state.frame), state.context_started.elapsed(), width),
                work.hints(width, room, "Esc"),
            )
        } else {
            (clip(&state.status_line(), width), vec![clip(&state.input_hint(), width)])
        };
        let indicator = crate::terminal::style::mode_indicator(&state.mode);
        let compact_extra = crate::terminal::scrollback::compact().then_some("Compact · Alt+M");
        let bg = crate::terminal::input::editor::background_label(state.shells, state.monitors, state.crons);
        let history_extra = crate::terminal::input::editor::history_position_label(
            state.history_index,
            state.history.len(),
        );
        let (footer_rows, use_theme_colors) = if let Some(feedback) = state.copy_feedback.as_deref()
        {
            (vec![clip(feedback, width)], true)
        } else if let Some(bar) = &state.status_bar {
            (
                bar.render_lines(&state.mode, bg.as_deref(), compact_extra, width),
                bar.use_theme_colors,
            )
        } else {
            let effort = compact_extra.map_or_else(
                || state.model_label.clone(),
                |extra| format!("{} · {extra}", state.model_label),
            );
            let row = crate::terminal::input::editor::status_footer(
                crate::terminal::style::status_mode(&state.mode), &effort, bg.as_deref(), width,
            );
            (vec![clip(&row, width)], true)
        };
        let mode = footer_rows.first().cloned().unwrap_or_default();
        // Counted from the frame's end: the footer rule, the footer rows, then the rows below the cursor.
        let cursor_from_end = crate::terminal::prompt_display::COMPOSER_CHROME_ROWS
            + footer_rows.len().saturating_sub(1)
            + draft_height
            - 1
            - draft_cursor_row;
        let rule = "─".repeat(width);
        let budget = if state.shell_expanded || state.inspected_shell.is_some() {
            (size.1 as usize).saturating_sub(10).max(2)
        } else {
            content_budget(size.1)
        };
        let panel = state.details.render(width, budget);
        self.panel_toggle = panel.toggle;
        self.panel_height = panel.lines.len();
        self.panel_viewport = panel.viewport;
        self.shell_rows = ShellRows::default();
        // The live content flows right below the transcript: the reasoning
        // preview, the streaming answer and running calls in the form they
        // keep once finished, so nothing jumps when they join the transcript.
        let mut running_start = None;
        let mut content: Vec<String> = if state.details.expanded {
            panel.lines.iter().map(|(text, _)| text.clone()).collect()
        } else {
            self.panel_toggle = None;
            self.panel_height = 0;
            // The reference CLI shows reasoning on its own, without the disclosure row.
            let thinking = state.partial.is_empty()
                && state.thinking_span.is_some()
                && state.group.as_ref().is_none_or(|group| group.calls.is_empty());
            let mut content = match &state.group {
                Some(group) if state.partial.is_empty() && !group.calls.is_empty() => group_lines(group, width),
                _ if thinking => thinking_lines(state, width, THINKING_PREVIEW_ROWS + 1),
                _ => streamed_rows(state, width, budget),
            };
            if !state.running.is_empty() {
                if !content.is_empty() { content.push(String::new()); }
                running_start = Some(content.len());
            }
            if !state.queued.is_empty() {
                // Messages waiting for the model, below all work in progress.
                content.extend(queued_rows(&state.queued, width));
            }
            content
        };
        let top_rule = crate::terminal::input::editor::top_border_with_label(
            width,
            history_extra.as_deref(),
            state.status_bar.as_ref().and_then(|bar| bar.context_note.as_ref()),
            color,
        );
        let mut lines = vec![
            String::new(),
            format!(
                "\x1b[{}m{}\x1b[0m",
                crate::terminal::style::activity(),
                status
            ),
            hints[0].clone(),
            top_rule,
        ];
        lines.extend(draft_rows);
        let closing_rule = lines.len();
        lines.push(rule);
        let footer_row = lines.len();
        let footer_count = footer_rows.len();
        for row in &footer_rows {
            lines.push(clip(row, width));
        }
        if !color {
            lines[1] = status;
        } else {
            use crossterm::style::{ResetColor, SetForegroundColor};
            let hint_color = if state.answer.is_some() {
                crate::terminal::style::accent()
            } else {
                crate::terminal::style::muted()
            };
            lines[2] = format!("{}{}{}", SetForegroundColor(hint_color), lines[2], ResetColor);
            let footer_color = if use_theme_colors {
                indicator
                    .as_ref()
                    .map(|(_, c)| *c)
                    .unwrap_or_else(crate::terminal::style::muted)
            } else {
                crate::terminal::style::muted()
            };
            for index in footer_row..footer_row + footer_count {
                lines[index] = format!(
                    "{}{}{}",
                    SetForegroundColor(footer_color),
                    lines[index],
                    ResetColor
                );
            }
            for index in [3, closing_rule] {
                lines[index] = format!(
                    "{}{}{}",
                    SetForegroundColor(crate::terminal::style::border()),
                    lines[index],
                    ResetColor
                );
            }
        }
        let styled_status = lines[1].clone();
        let styled_rule = lines[closing_rule].clone();
        let styled_footer = lines[footer_row].clone();
        // A blank row above the input box, as at the idle prompt, so the
        // finished turn hands over without moving the box.
        lines.insert(3, String::new());
        let menu = state.menu();
        if !menu.is_empty() && !state.details.expanded {
            // The `/` menu sits right above the input box.
            let selected = state.menu_selected.min(menu.len() - 1);
            let shown = menu.len().min(5);
            let name_width = menu.iter().map(|(name, _)| name.width()).max().unwrap_or(0) + 2;
            let start = selected.saturating_sub(shown - 1);
            let rows: Vec<String> = menu.iter().enumerate().skip(start).take(shown).map(|(index, (name, description))| {
                let prefix = if index == selected { "  \u{276f} " } else { "    " };
                let row = clip(&format!("{prefix}{name:<name_width$}{description}"), width);
                match (color, index == selected) {
                    (false, _) => row,
                    (true, true) => format!("{}{row}\x1b[0m", crossterm::style::SetForegroundColor(crate::terminal::style::selected())),
                    (true, false) => format!("{}{row}\x1b[0m", crossterm::style::SetForegroundColor(crate::terminal::style::muted())),
                }
            }).collect();
            lines.splice(4..4, rows);
        }
        // Between the turn status and editor; preserve the cursor's distance
        // from the bottom and reserve input room on small screens.
        let mut agent_rows = crate::background_commands::agent_rows(&state.agent_panel, width);
        let limit = (size.1 as usize).saturating_sub(10).min(8);
        if agent_rows.len() > limit && limit > 1 {
            let hidden = agent_rows.len() - limit + 1;
            agent_rows.truncate(limit - 1);
            agent_rows.push(clip(&format!("  … {hidden} more agents"), width));
        } else { agent_rows.truncate(limit); }
        lines.splice(3..3, agent_rows);
        lines.splice(3..3, hints.into_iter().skip(1).map(|hint| {
            if color {
                format!("{}{}\x1b[0m", crossterm::style::SetForegroundColor(crate::terminal::style::muted()), hint)
            } else {
                hint
            }
        }));
        let mut notices = Vec::new();
        if !state.notices.is_empty() {
            notices.push(String::new());
            for notice in &state.notices {
                notices.extend(terminal_text(notice).lines().map(|line| clip(line, width)));
                notices.push(String::new());
            }
        }
        if !state.todos_collapsed && state.choice.is_none() && state.mcp_menu.is_none() {
            // Part of the composer, not the scrolling tool output. Leave room
            // for the input and at least one complete running call on short screens.
            let reserved = 1 + lines.len() + notices.len() + if running_start.is_some() { 2 } else { 0 };
            let room = (size.1 as usize).saturating_sub(reserved);
            let todos = state.todo_preview.render(&state.todos, width, room, true);
            lines.splice(1..1, todos.iter().map(|row| crate::terminal::picker::render_display_line(row, color)));
        }
        let mut content_limit = budget;
        let mut separate = self.scrollback.needs_separator();
        if let Some(start) =
            running_start.filter(|_| !crate::terminal::scrollback::compact() && !self.history_view.active())
        {
            let adjacent = start == 0 && self.first_running_header_logged(state);
            let minimum = state.running.len() * 2 - usize::from(adjacent);
            let available = (size.1 as usize).saturating_sub(1 + lines.len() + notices.len());
            separate &= !adjacent || minimum > available;
            let suffix = content.split_off(start);
            let skip = suffix.len().saturating_sub(available.saturating_sub(minimum));
            let suffix = &suffix[skip..];
            let room = available.saturating_sub(suffix.len()).min(budget.max(minimum + 1));
            let (mut running, shell) = running_lines(state, width, budget, color, room, adjacent);
            blink_markers(&mut running, state.frame);
            // Only the preview above these complete call groups may be trimmed.
            content_limit = budget.max(running.len() + suffix.len()).min(available);
            self.shell_rows = shell;
            self.shell_rows.shift(start, 0);
            content.extend(running);
            content.extend_from_slice(suffix);
        }
        if content.len() > content_limit {
            let skip = content.len() - content_limit;
            content.drain(..skip);
            self.shell_rows.shift(0, skip);
        }
        // One blank row separates the content from the transcript, as it will
        // once the content is written there.
        if !content.is_empty() && separate {
            content.insert(0, String::new());
            self.shell_rows.shift(1, 0);
            self.panel_toggle = self.panel_toggle.map(|mut hit| {
                hit.row += 1;
                hit
            });
        }
        content.extend(notices);
        let choice_rows = state
            .choice
            .as_ref()
            .map(|choice| choice_lines(choice, &state.kept, &state.typeahead, &lines[1], &mode, width, size.1 as usize));
        if choice_rows.is_some() {
            // The approval box takes the place of the streaming area.
            content.clear();
            self.panel_toggle = None;
            self.panel_height = 0;
            self.shell_rows = ShellRows::default();
        }
        let choice_cursor = choice_rows
            .as_ref()
            .map(|(_, selected, column)| (*selected, *column));
        let rows = (size.1 as usize).max(1);
        let compact = crate::terminal::scrollback::compact();
        // The inline frame leaves a physical row for the terminal cursor.
        // The alternate-screen history viewport owns the entire height.
        let limit = if compact || self.history_view.active() {
            rows
        } else {
            rows.saturating_sub(1).max(1)
        };
        let menu_rows = if let Some(tasks) =
            state.task_panel.as_mut().filter(|_| choice_rows.is_none())
        {
            content.clear();
            let (lines, cursor) = tasks.render(size.0.into(), limit);
            let from_end = lines.len() - cursor;
            let rows = lines
                .iter()
                .map(|line| crate::terminal::picker::render_display_line(line, color))
                .collect();
            Some((rows, from_end, 1))
        } else if choice_rows.is_none() {
            state.mcp_menu.as_ref().map(|menu| {
                let menu_budget = (size.1 as usize).saturating_sub(6).max(6);
                let (display_lines, cursor_row) = menu.render(width, menu_budget);
                let mut rows = vec![String::new(), styled_status, styled_rule.clone()];
                let menu_start = rows.len();
                for line in &display_lines {
                    rows.push(crate::terminal::picker::render_display_line(line, color));
                }
                rows.push(styled_rule);
                rows.push(styled_footer);
                let selected_from_end = rows.len().saturating_sub(menu_start + cursor_row).max(1);
                (rows, selected_from_end, 1)
            })
        } else {
            None
        };
        let panel_cursor =
            choice_cursor.or_else(|| menu_rows.as_ref().map(|(_, selected, column)| (*selected, *column)));
        if let Some((rows, _, _)) = choice_rows.or(menu_rows) {
            lines = rows;
        }
        self.input_box = panel_cursor.is_none();
        self.box_height = 2 + draft_height + footer_rows.len();
        self.composer_height = lines.len();
        if compact && !self.history_view.active() {
            self.refresh_history(state, width, size.1);
            self.history_view.show_compact((size.1 as usize).saturating_sub(lines.len()))?;
        }
        if self.history_view.active() {
            self.size = size;
            self.refresh_history(state, width, size.1);
            let input_row = lines
                .len()
                .saturating_sub(panel_cursor.map_or(cursor_from_end, |(row, _)| row));
            let cursor_column = panel_cursor.map_or(draft_column.min(width), |(_, column)| column);
            self.lines = lines.clone();
            self.content_bottom = None;
            self.history_view
                .draw(&lines, input_row, cursor_column, size)?;
            return Ok(());
        }
        let mut content_rows = content.len();
        content.extend(lines);
        let mut lines = content;
        let mut input_row = lines.len().saturating_sub(panel_cursor.map_or(cursor_from_end, |(row, _)| row));
        if lines.len() > limit {
            let viewport = crate::terminal::prompt_display::viewport(lines.len(), input_row, limit);
            let removed = viewport.start;
            lines = lines[viewport].to_vec();
            input_row = input_row.saturating_sub(removed);
            content_rows = content_rows.saturating_sub(removed);
            self.panel_toggle = self.panel_toggle.and_then(|mut hit| {
                hit.row = hit.row.checked_sub(removed)?;
                (hit.row < lines.len()).then_some(hit)
            });
            self.panel_height = self.panel_height.saturating_sub(removed).min(lines.len());
            self.shell_rows.shift(0, removed);
        }
        let cursor_column = match panel_cursor {
            Some((_, column)) => column,
            None => draft_column.min(width),
        };
        let Some(out) = self.place(lines, content_rows, input_row, cursor_column, size, &mut || {
            crate::terminal::cursor_position().map_or(0, |(_, row)| row as usize)
        }) else {
            return Ok(());
        };
        write(&out)?;
        let top = self.top.unwrap_or(0);
        let origin = top;
        let mut background = self.scrollback.screen(origin, size.1);
        for (index, text) in self.lines.iter().enumerate() {
            if let Some(row) = background.get_mut(origin as usize + index) { *row = text.clone(); }
        }
        if self.scrollback.has_welcome() { return Ok(()); }
        self.pinned.draw(width, size.1 as usize, &background)
    }
}

pub(super) fn write(text: &str) -> io::Result<()> {
    let mut output = crate::terminal_output::stderr_locked();
    // Synchronized output: terminals that support it present the whole update
    // at once; others ignore the private mode.
    output.write_all(b"\x1b[?2026h")?;
    output.write_all(text.as_bytes())?;
    output.write_all(b"\x1b[?2026l")?;
    output.flush()
}
pub(super) fn paint_selection_badge(
    screen: &Frame,
    selection: &crate::terminal::mouse_selection::Selection,
    selection_copy: Option<(usize, bool)>,
    badge: &mut crate::terminal::corner_badge::CornerBadge,
) -> io::Result<()> {
    if screen.history_view.active() {
        return badge.clear();
    }
    let text = if selection.retained() {
        Some(crate::terminal::corner_badge::copy_hint())
    } else {
        selection_copy
            .map(|(characters, copied)| crate::terminal::corner_badge::copy_result(characters, copied))
    };
    match text.zip(screen.content_bottom) {
        Some((text, row)) => badge.show(row, &text),
        None => badge.clear(),
    }
}
