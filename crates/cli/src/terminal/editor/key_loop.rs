use super::*;

impl PromptEditor {
    pub(super) fn readline_raw(
        &mut self,
        prompt: &str,
        yielded: &std::sync::atomic::AtomicBool,
    ) -> io::Result<Option<crate::terminal::input::PromptEvent>> {
        // Capture both tool disclosure clicks and drag selection.
        execute!(crate::terminal_output::stderr(), EnableBracketedPaste, EnableMouseCapture)?;
        let mut input_reader = crate::terminal::paste_input::Reader::new()?;
        let mut above = crate::terminal::scrollback::Scrollback::handoff();
        let mut buffer = self.resume_buffer();
        // As in the reference CLI, a stashed draft returns after the prompt
        // that was sent instead.
        let mut restored = false;
        {
            let mut stash = crate::terminal::stash();
            if stash.1 && buffer.chars.is_empty() {
                if let Some(text) = stash.0.take() {
                    buffer.set(&text);
                    restored = true;
                }
                stash.1 = false;
            }
        }
        // Undo history: each change pushes the state before it.
        let mut undo = Vec::new();
        let mut last_state = buffer.clone();
        let mut kill_hint = false;
        let mut copy_feedback = self.paste_warning.take();
        let mut selection_copy: Option<(usize, bool)> = None;
        let mut selection_copy_at: Option<std::time::Instant> = None;
        let mut badge = crate::terminal::corner_badge::CornerBadge::default();
        let mut clear_esc: Option<std::time::Instant> = None;
        let mut todo_list = self.read_todos();
        let mut todo_preview = crate::terminal::todos::Preview::default();
        let mut keybinding_pending = crate::keybindings::Pending::default();
        // A finished turn left its input box on the bottom rows; the first
        // frame below redraws it in place.
        let mut screen = Screen::pinned();
        screen.top = crate::terminal::take_handoff();
        screen.align_transcript = !above.has_welcome()
            && !above.all().is_empty()
            && !self.after_command;
        let mut command_overlay = CommandOverlay::default();
        let mut selection = crate::terminal::mouse_selection::Selection::default();
        let mut pinned = crate::terminal::pinned_prompt::PinnedPrompt {
            text: above.latest_prompt().to_owned(),
            ..Default::default()
        };
        let mut history_view = crate::terminal::transcript_pager::HistoryView::default();
        // The turn that just ended may leave a scrolled-up place to keep.
        let mut parked = crate::terminal::transcript_pager::HistoryView::take_parked();
        let mut selected = 0usize;
        let mut history_pos = self.history.len();
        let mut draft = String::new();
        let mut menu_hidden = false;
        // `?` on an empty prompt shows shortcuts in place of the footer.
        let mut shortcuts = false;
        // Poll the background counts right away: a task may already be running
        // when this prompt opens, and the real counts are set during a turn.
        let mut last_shell_count = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(1))
            .unwrap_or_else(std::time::Instant::now);
        let mut agents: Vec<String> = Vec::new();
        let mut agent_records = Vec::<crate::background_commands::Agent>::new();
        let mut subagents: Option<crate::terminal::subagents::View> = None;
        let mut agent_detail: Option<crate::background_commands::HistoryAddress> = None;
        let mut agent_preview = String::new();
        let mut agent_scroll = 0usize;
        let mut selection_size = None;
        let mut copy_click = crate::terminal::mouse_selection::CopyClick::default();
        let mut last_agents = std::time::Instant::now() - std::time::Duration::from_secs(5);
        // ← twice on an empty prompt opens the agents and tasks view.
        let mut left_press: Option<std::time::Instant> = None;
        // A second Esc on an empty prompt within a second opens /rewind.
        let mut last_esc: Option<std::time::Instant> = None;
        // With /vim on, Some while in normal mode; each prompt starts inserting.
        let mut vim_normal: Option<crate::terminal::vim::Normal> = None;
        // A suggestion belongs to the turn before this prompt; drop stale ones.
        self.suggestion = None;
        // Files may have changed since the last prompt; list them again on `@`.
        self.files = None;
        loop {
            if crate::vault_panel::has_arguments(&buffer.chars) {
                buffer.set(crate::vault_panel::REJECTED);
                menu_hidden = true;
            }
            if selection_copy.is_some()
                && selection_copy_at
                    .is_some_and(|at| at.elapsed() >= std::time::Duration::from_secs(2))
            {
                selection_copy = None;
                selection_copy_at = None;
            }
            if yielded.load(std::sync::atomic::Ordering::Acquire) {
                self.preserve_cycle_draft(&buffer);
                command_overlay.clear_to(&mut crate::terminal_output::stderr_locked())?;
                drop(subagents.take());
                history_view.close()?;
                screen.clear()?;
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "Prompt yielded"));
            }
            if let Some(view) = &mut subagents {
                view.draw()?;
                if let Some(event) = read_editor_event(&mut input_reader)? {
                    if view.event(&event) {
                        subagents = None;
                        let (cols, rows) = crate::terminal::size();
                        let composer_lines = screen.height.max(5);
                        repaint_main_viewport(&above, &mut screen, composer_lines, cols, rows)?;
                        screen.invalidated = true;
                        history_view.invalidate();
                    }
                }
                continue;
            }
            if let Some((label, _)) = &self.effort_control {
                self.effort = label
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
            }
            if let Some(notices) = &self.notices {
                while subagents.is_none() {
                    let Ok(notice) = notices.try_recv() else {
                        break;
                    };
                    command_overlay.clear_to(&mut crate::terminal_output::stderr_locked())?;
                    history_view.close()?;
                    screen.finish("", "", &mut above)?;
                    write_notice(
                        &mut crate::terminal_output::stderr(),
                        &mut above,
                        &notice,
                        crate::terminal::size().0.saturating_sub(1) as usize,
                    )?;
                    crate::terminal_output::stderr().flush()?;
                    screen = Screen::pinned();
                    screen.align_transcript = !above.has_welcome();
                }
            }
            let observations: Vec<_> = self
                .observations
                .as_ref()
                .map(|observations| {
                    let mut messages = Vec::new();
                    while let Ok(message) = observations.try_recv() {
                        messages.push(message);
                    }
                    messages
                })
                .unwrap_or_default();
            if !observations.is_empty() {
                if observations_refresh_todos(&observations) {
                    todo_preview = Default::default();
                    todo_list = self.read_todos();
                }
                let width = crate::terminal::size().0.saturating_sub(1).max(4) as usize;
                // Only new conversation rows require tearing down the pinned
                // frame. A status or Ctrl+O refresh must leave the menu, the
                // history pager and the scrollback exactly as they are.
                let writes_scrollback = observations_write_scrollback(&observations);
                if writes_scrollback {
                    command_overlay.clear_to(&mut crate::terminal_output::stderr_locked())?;
                    history_view.close()?;
                    screen.finish("", "", &mut above)?;
                }
                for message in observations {
                    self.apply_observation(
                        message,
                        &mut crate::terminal_output::stderr(),
                        &mut above,
                        width,
                    )?;
                }
                if writes_scrollback {
                    crate::terminal_output::stderr().flush()?;
                    screen = Screen::pinned();
                    screen.align_transcript = !above.has_welcome();
                }
            }
            if let Some(suggestions) = &self.suggestions {
                while let Ok(suggestion) = suggestions.try_recv() {
                    self.suggestion = suggestion;
                }
            }
            // Tasks start during turns, after this prompt set its counts, so the
            // counter is polled even when the footer shows none; the frame diff
            // below repaints the footer whenever the label changes.
            self.poll_background(&mut last_shell_count, std::time::Instant::now());
            if buffer.chars != last_state.chars {
                undo.push(std::mem::replace(&mut last_state, buffer.clone()));
                if undo.len() > 200 {
                    undo.remove(0);
                }
            }
            last_state.cursor = buffer.cursor;
            let (cols, rows) = crate::terminal::size();
            let width = cols.saturating_sub(1).max(4) as usize;
            if last_agents.elapsed() >= std::time::Duration::from_secs(1) {
                last_agents = std::time::Instant::now();
                if let Some((_background, records, lines)) = self.poll_agent_rows(width) {
                    agent_records = records;
                    agents = lines;
                    if let (Some(id), Some(details)) = (&agent_detail, &self.agent_details) {
                        agent_preview = details(id);
                    }
                }
            }
            let text = buffer.text();
            let ghost = self
                .suggestion
                .as_ref()
                .filter(|_| buffer.chars.is_empty())
                .map(|g| g.saved.text.clone());
            let mention_query = mention(&text)
                .filter(|_| buffer.cursor == buffer.chars.len())
                .map(str::to_owned);
            let mentioned: Vec<(String, String)> = match (&mention_query, &self.workspace) {
                (Some(query), Some(root)) if !menu_hidden => {
                    let root = root.clone();
                    let files = self.files.get_or_insert_with(|| {
                        deepseek_code_core::services::project_files::list(&root)
                    });
                    mention_matches(files, query)
                }
                _ => Vec::new(),
            };
            let arguments = if mention_query.is_none() && buffer.cursor == buffer.chars.len() {
                argument_matches(&text, &self.provider_ids)
            } else {
                Vec::new()
            };
            let entries: &[(String, String)] = if mention_query.is_some() {
                &mentioned
            } else if !arguments.is_empty() {
                &arguments
            } else {
                &self.commands
            };
            let items = if menu_hidden {
                vec![]
            } else if mention_query.is_some() || !arguments.is_empty() {
                (0..entries.len()).collect()
            } else {
                matches(entries, &text)
            };
            selected = selected.min(items.len().saturating_sub(1));
            // Wrap by display cells, never by UTF-8 bytes. Keep cursor in viewport.
            let prompt = clipped(prompt, width.saturating_sub(2));
            let (shown, cursor) = buffer.pastes.display(&buffer.chars, buffer.cursor);
            let chars = shown.as_ref();
            let (input_lines, positions) =
                crate::terminal::prompt_display::layout(&prompt, chars, width.saturating_sub(1));
            let (cursor_row, cursor_col) = positions[cursor.min(chars.len())];
            let max_input = (rows as usize / 3).max(1);
            // The first tip sits above the box, keeping the idle and live composer aligned.
            let show_tip = rows >= 12 && self.history.is_empty();
            let hint_rows = usize::from(show_tip)
                + usize::from(!self.details.entries.is_empty())
                + self
                    .observation_status
                    .as_ref()
                    .map_or(0, |status| status.footer.lines().count());
            let first = cursor_row.saturating_sub(max_input - 1);
            let input_height = input_lines.len().saturating_sub(first).min(max_input);
            let background = background_label(self.shells, self.monitors, self.crons);
            let history_hint = history_position_label(history_pos, self.history.len());
            let footer = {
                // As in the reference CLI: the mode label, or "? for shortcuts" in ask mode.
                let mut parts = vec![if text.starts_with('!') {
                    "! shell mode: runs in your shell, output joins the conversation".to_owned()
                } else if crate::session::is_memory_note(&text) {
                    "# memory: saves this line to the project's AGENTS.md or CLAUDE.md".to_owned()
                } else {
                    crate::terminal::style::mode_indicator(&self.permission_mode)
                        .map_or_else(|| "? for shortcuts".to_owned(), |(label, _)| label)
                }];
                if ghost.is_some() {
                    parts.push("tab to accept suggestion".into());
                }
                if self.details.entries.is_empty()
                    && !self.transcript.is_empty()
                    && !self.transcript_printed
                {
                    parts.push("ctrl+o transcript".into());
                }
                if !agents.is_empty() && self.shells == 0 && self.monitors == 0 && self.crons == 0 {
                    parts.insert(1, "\u{2193} to manage".into());
                }
                parts.push("\u{2190} for agents".into());
                if left_press.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1)) {
                    parts = vec!["Press \u{2190} again to open agents".into()];
                }
                if let Some(label) = &background {
                    parts.insert(1, label.clone());
                }
                if kill_hint {
                    parts.push("Ctrl+Y to paste deleted text".into());
                }
                if crate::terminal::stash().0.is_some() {
                    parts.push("\u{203a} stashed".into());
                }
                if restored {
                    parts.push("Draft restored".into());
                }
                if buffer.chars.contains(&'\n') {
                    parts.push(format!("ctrl+g to edit in {}", external_editor()));
                }
                if clear_esc.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1)) {
                    parts = vec!["Esc again to clear".into()];
                }
                if last_esc.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1)) {
                    parts = vec!["esc again to rewind".into()];
                }
                // As in the reference CLI: `-- INSERT -- ` leads the footer in
                // insert mode; normal mode has no label.
                let left = if self.vim && vim_normal.is_none() {
                    format!("-- INSERT -- {}", parts.join(" \u{b7} "))
                } else {
                    parts.join(" \u{b7} ")
                };
                match self
                    .effort
                    .as_ref()
                    .filter(|label| left.width() + 2 + label.width() <= width)
                {
                    Some(label) => format!(
                        "{left}{}{label}",
                        " ".repeat(width - left.width() - label.width())
                    ),
                    None => left,
                }
            };
            let status_bar_data = self.status_bar.as_ref().and_then(|shared| {
                shared
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone()
            });
            let use_status_bar = !text.starts_with('!')
                && !crate::session::is_memory_note(&text)
                && copy_feedback.is_none();
            let footer_lines: Vec<DisplayLine> = if use_status_bar {
                if let Some(data) = &status_bar_data {
                    let style = if data.use_theme_colors {
                        match crate::terminal::style::mode_indicator(&self.permission_mode) {
                            Some((_, color)) => TextStyle::Colored(color),
                            None => TextStyle::Muted,
                        }
                    } else {
                        TextStyle::Muted
                    };
                    data.render_lines(
                        &self.permission_mode,
                        background.as_deref(),
                        None,
                        width,
                    )
                    .into_iter()
                    .map(|row| (clipped(&row, width), style))
                    .collect()
                } else {
                    let row = status_footer(
                        crate::terminal::style::status_mode(&self.permission_mode),
                        self.effort.as_deref().unwrap_or_default(),
                        background.as_deref(),
                        width,
                    );
                    let style = match crate::terminal::style::mode_indicator(&self.permission_mode) {
                        Some((_, color)) => TextStyle::Colored(color),
                        None => TextStyle::Muted,
                    };
                    vec![(clipped(&row, width), style)]
                }
            } else {
                let row = copy_feedback.as_deref().unwrap_or(&footer);
                let style = match crate::terminal::style::mode_indicator(&self.permission_mode) {
                    Some((_, color)) => TextStyle::Colored(color),
                    _ => TextStyle::Muted,
                };
                vec![(clipped(row, width), style)]
            };
            let footer_rows = footer_lines.len();
            let panel_budget = (rows as usize)
                .saturating_sub(
                    input_height
                        + 4
                        + footer_rows
                        + hint_rows
                        + if items.is_empty() { 0 } else { 4 },
                )
                .min(12);
            let panel = self.details.render(width, panel_budget);
            let panel_height = panel.lines.len();
            let mut lines = panel.lines;
            // Five one-line entries at a time above the input box, as in the
            // reference CLI.
            let available = (rows as usize)
                .saturating_sub(panel_height + input_height + 2 + hint_rows + footer_rows + 1)
                .min(MENU_ROWS);
            let heights = vec![1; items.len()];
            let (start, end) = menu_page(&heights, selected, available);
            let longest = items[start..end]
                .iter()
                .map(|index| entries[*index].0.width())
                .max()
                .unwrap_or(0);
            let name_width = (longest + 2).clamp(12, (width / 3).max(12)).min(width / 2);
            for (position, index) in items.iter().enumerate().take(end).skip(start) {
                let (name, desc) = &entries[*index];
                let prefix = if position == selected {
                    "  \u{276f}"
                } else {
                    "   "
                };
                let label = clipped(name, name_width);
                let style = if position == selected {
                    TextStyle::Selected
                } else {
                    TextStyle::Muted
                };
                let room = width.saturating_sub(name_width + 6);
                let first = desc.lines().next().unwrap_or_default();
                let description = if first.width() > room || desc.lines().nth(1).is_some() {
                    format!("{}\u{2026}", clipped(first, room.saturating_sub(1)))
                } else {
                    first.to_owned()
                };
                let pad = name_width.saturating_sub(label.width());
                lines.push((
                    clipped(
                        &format!("{prefix} {label}{}  {description}", " ".repeat(pad)),
                        width,
                    ),
                    style,
                ));
            }
            if items.is_empty()
                && mention_query.is_none()
                && !menu_hidden
                && text.len() > 1
                && text.starts_with('/')
                && !text.contains(char::is_whitespace)
            {
                lines.push((
                    clipped(&format!("  No commands match \"{text}\""), width),
                    TextStyle::Muted,
                ));
            }
            let command_menu: Vec<DisplayLine> = lines.drain(panel_height..).collect();
            if self.observation_status.is_none() {
                let visible = crate::terminal::TODOS_VISIBLE.load(std::sync::atomic::Ordering::Relaxed);
                let budget = (rows as usize).saturating_sub(10);
                if visible && todo_list.len() <= budget.min(12) {
                    for (row, done, current) in crate::terminal::todo_rows(&todo_list, width) {
                        lines.push((
                            row,
                            if done {
                                TextStyle::Muted
                            } else if current {
                                TextStyle::Selected
                            } else {
                                TextStyle::Plain
                            },
                        ));
                    }
                } else if visible || !agents.is_empty() {
                    lines.extend(todo_preview.render(&todo_list, width, budget, false));
                }
            }
            // Keep the same agent panel above the editor between turns.
            let limit = (rows as usize).saturating_sub(10).min(8);
            lines.extend(
                agents
                    .iter()
                    .take(limit)
                    .map(|row| (clipped(row, width), TextStyle::Muted)),
            );
            if !self.details.entries.is_empty() {
                lines.push((
                    clipped("Ctrl+O details \u{00b7} PgUp/PgDn scroll", width),
                    TextStyle::Muted,
                ));
            }
            if show_tip {
                let tips = [
                    "  \u{23bf}  Tip: Type / to browse available commands.",
                    "  \u{23bf}  Tip: Use /color and /rename to tell multiple sessions apart.",
                    "  \u{23bf}  Tip: Use /btw to ask a side question while the model works.",
                ];
                lines.push((
                    clipped(tips[self.history.len() % tips.len()], width),
                    TextStyle::Muted,
                ));
            }
            // The read-only owner stays directly above the box, so scrolling
            // output cannot hide the fact that prompts are disabled.
            let observation_row = lines.len();
            if let Some(status) = &self.observation_status {
                for (idx, line) in status.footer.lines().enumerate() {
                    let style = if idx == 0 {
                        TextStyle::Accent
                    } else {
                        TextStyle::Muted
                    };
                    lines.push((clipped(line, width), style));
                }
            }
            // Reserved composer spacing, even for new or resumed sessions.
            lines.push((String::new(), TextStyle::Plain));
            let menu_height = lines.len() - panel_height;
            lines.push((
                top_border_with_label(
                    width,
                    history_hint.as_deref(),
                    status_bar_data.as_ref().and_then(|bar| bar.context_note.as_ref()),
                    std::env::var_os("NO_COLOR").is_none(),
                ),
                TextStyle::Border,
            ));
            match &ghost {
                // The suggestion is placeholder text: dim, with the cursor before it.
                Some(suggestion) => lines.push((
                    clipped(&format!("{prompt}{}", suggestion.replace('\n', " ")), width),
                    TextStyle::Muted,
                )),
                None => lines.extend(
                    input_lines
                        .iter()
                        .skip(first)
                        .take(max_input)
                        .map(|s| (s.clone(), TextStyle::Plain)),
                ),
            }
            lines.push(("\u{2500}".repeat(width), TextStyle::Border));
            if shortcuts && items.is_empty() {
                lines.extend(
                    crate::terminal::style::shortcut_rows(width)
                        .into_iter()
                        .map(|row| (clipped(&row, width), TextStyle::Muted)),
                );
            } else {
                lines.extend_from_slice(&footer_lines);
            }
            let mut input_row = panel_height + menu_height + cursor_row - first + 1;
            if self.observation_status.is_some() && !self.observation_todos_collapsed {
                // Reserve the actual composer, footer and menu before sizing the
                // list. Even in a short terminal the read-only status stays visible.
                let budget = (rows as usize).saturating_sub(lines.len() + command_menu.len().max(1));
                let todos = todo_preview.render(&todo_list, width, budget, true);
                input_row += todos.len();
                lines.splice(observation_row..observation_row, todos);
            }
            // In native scrollback, draw pending tools in the removable frame.
            // Only their completed result blocks belong in terminal history.
            let mut native_tool_rows = 0;
            if !history_view.active() && !crate::terminal::scrollback::compact() {
                if let Some(status) = &self.observation_status {
                    native_tool_rows = status.running_tools.len()
                        .min((rows as usize).saturating_sub(lines.len()));
                    lines.splice(0..0, status.running_tools.iter()
                        .take(native_tool_rows)
                        .map(|line| (clipped(line, width), TextStyle::Muted)));
                    input_row += native_tool_rows;
                }
            }
            history_view.set_pinned(&pinned.text, width);
            history_view.set_messages(above.message_count());
            if let Some(position) = parked.take() {
                history_view.refresh(
                    &[],
                    &self.observation_history_rows(&above, width),
                    width,
                    (rows as usize).saturating_sub(lines.len()),
                );
                history_view.open_parked(position, above.welcome_lines().len())?;
            }
            if crate::terminal::scrollback::compact() && !history_view.active() {
                command_overlay.clear_to(&mut crate::terminal_output::stderr_locked())?;
                history_view.refresh(
                    &[],
                    &self.observation_history_rows(&above, width),
                    width,
                    (rows as usize).saturating_sub(lines.len()),
                );
                history_view.show_compact((rows as usize).saturating_sub(lines.len()))?;
            }
            if history_view.active() {
                history_view.refresh(
                    &[],
                    &self.observation_history_rows(&above, width),
                    width,
                    (rows as usize).saturating_sub(lines.len()),
                );
                let color = std::env::var_os("NO_COLOR").is_none();
                let composer: Vec<String> = lines
                    .iter()
                    .map(|(text, style)| {
                        let foreground = match style {
                            TextStyle::Colored(color) => Some(*color),
                            TextStyle::Accent => Some(crate::terminal::style::accent()),
                            TextStyle::Success => Some(crate::terminal::style::success()),
                            TextStyle::Border => Some(crate::terminal::style::border()),
                            TextStyle::Plain => None,
                            TextStyle::Muted => Some(crate::terminal::style::muted()),
                            TextStyle::Selected => Some(crate::terminal::style::selected()),
                        };
                        match foreground.filter(|_| color) {
                            Some(foreground) => {
                                format!("{}{text}{}", SetForegroundColor(foreground), ResetColor)
                            }
                            None => text.clone(),
                        }
                    })
                    .collect();
                let overlay_rows: Vec<String> = command_menu
                    .iter()
                    .map(|(text, style)| {
                        let foreground = match style {
                            TextStyle::Selected => crate::terminal::style::selected(),
                            _ => crate::terminal::style::muted(),
                        };
                        if color {
                            format!("\x1b[0m{}{text}\x1b[0m", SetForegroundColor(foreground))
                        } else {
                            format!("\x1b[0m{text}\x1b[0m")
                        }
                    })
                    .collect();
                let input_box_top = input_row.saturating_sub(cursor_row - first + 1);
                if !selection.retained() {
                    history_view.draw_with_overlay(
                        &composer,
                        &overlay_rows,
                        input_box_top,
                        input_row,
                        cursor_col,
                        (cols, rows),
                    )?;
                    command_overlay.discard();
                }
            } else if !selection.retained() {
                if screen.will_reposition(lines.len(), rows as usize) {
                    command_overlay.clear_to(&mut crate::terminal_output::stderr_locked())?;
                }
                if screen.height == 0 && above.needs_separator() {
                    if let Some(top) = screen.top {
                        execute!(crate::terminal_output::stderr(), MoveTo(0, top))?;
                        screen.top = Some(top.saturating_add(1).min(rows.saturating_sub(1)));
                    }
                    write!(crate::terminal_output::stderr(), "\r\n")?;
                    crate::terminal_output::stderr().flush()?;
                    above.push(String::new(), None);
                }
                screen.draw(&lines, input_row, cursor_col)?;
                above.update_welcome(screen.transcript_end.unwrap_or(0));
            }
            if !selection.retained() && !history_view.active() {
                let composer: Vec<String> = lines.iter().map(|(text, _)| text.clone()).collect();
                let origin = screen.top.unwrap_or(0);
                let mut background = above.screen(
                    screen.transcript_end.unwrap_or(origin as usize) as u16,
                    rows,
                );
                for (index, text) in composer.iter().enumerate() {
                    if let Some(row) = background.get_mut(origin as usize + index) {
                        *row = text.clone();
                    }
                }
                let input_box_top = input_row.saturating_sub(cursor_row - first + 1);
                let bottom = (screen.top.unwrap_or(0) as usize) + input_box_top;
                command_overlay.draw_to(
                    &mut crate::terminal_output::stderr_locked(),
                    &command_menu,
                    bottom,
                    &background,
                )?;
                if !crate::terminal::scrollback::compact() && !above.has_welcome() {
                    pinned.draw(width, rows as usize, &background)?;
                }
            }
            if agent_detail.is_some() {
                crate::terminal::live::draw_inspection(
                    "Agent execution · ↑/↓ scroll · Esc to close",
                    &agent_preview,
                    true,
                    agent_scroll,
                )?;
            }
            let badge_text = if selection.retained() {
                Some(crate::terminal::corner_badge::copy_hint())
            } else {
                selection_copy
                    .map(|(characters, copied)| {
                        crate::terminal::corner_badge::copy_result(characters, copied)
                    })
            };
            let badge_row = if history_view.active() {
                rows.checked_sub(lines.len() as u16 + 1)
            } else {
                screen.top.and_then(|top| top.checked_sub(1))
            };
            match badge_text.zip(badge_row) {
                Some((text, row)) => badge.show(row, &text)?,
                None => badge.clear()?,
            }
            let Some(event) = read_editor_event(&mut input_reader)? else {
                continue;
            };
            // Remove the overlay before an event that can resize, scroll, open
            // a modal/view, or repaint its background. Ordinary typing and menu
            // navigation keep the overlay in place so it updates without
            // flashing the background underneath.
            if !matches!(&event, Event::Key(_))
                || agent_detail.is_some()
                || crate::terminal::shortcuts::requested_in_input(&event, buffer.chars.is_empty())
                || matches!(&event, Event::Key(key) if key.kind != KeyEventKind::Release && key.modifiers.contains(KeyModifiers::ALT) && matches!(key.code, KeyCode::Left | KeyCode::Right))
            {
                command_overlay.clear_to(&mut crate::terminal_output::stderr_locked())?;
            }
            if matches!(&event, Event::Key(key) if key.kind != KeyEventKind::Release && key.modifiers.contains(KeyModifiers::ALT) && matches!(key.code, KeyCode::Left | KeyCode::Right))
            {
                if let Some((context, session)) = &self.subagent_context {
                    let mut view =
                        crate::terminal::subagents::View::new(context.clone(), session.clone());
                    if !view.event(&event) {
                        history_view.close()?;
                        view.enter()?;
                        subagents = Some(view);
                    }
                    continue;
                }
            }
            if crate::terminal::shortcuts::requested_in_input(&event, buffer.chars.is_empty()) {
                selection.clear()?;
                let background = covered_rows(&screen, &history_view, &above, &lines, rows);
                crate::terminal::shortcuts::show(
                    crate::terminal::shortcuts::Context::Input,
                    &background,
                    &mut || read_editor_event(&mut input_reader),
                )?;
                screen.invalidated = true;
                continue;
            }
            if agent_detail.is_some() {
                match &event {
                    Event::Key(key) if key.code == KeyCode::Esc => {
                        agent_detail = None;
                        history_view.invalidate();
                        if !history_view.active() {
                            write!(
                                crate::terminal_output::stderr(),
                                "{}",
                                above.repaint(
                                    screen
                                        .transcript_end
                                        .unwrap_or(screen.top.unwrap_or(0) as usize)
                                        as u16,
                                    rows,
                                    cols
                                )
                            )?;
                            crate::terminal_output::stderr().flush()?;
                        }
                        screen.invalidated = true;
                        continue;
                    }
                    Event::Key(key) if key.code == KeyCode::Up => {
                        agent_scroll += 1;
                        continue;
                    }
                    Event::Key(key) if key.code == KeyCode::Down => {
                        agent_scroll = agent_scroll.saturating_sub(1);
                        continue;
                    }
                    Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollUp => {
                        agent_scroll += 1;
                        continue;
                    }
                    Event::Mouse(mouse) if mouse.kind == MouseEventKind::ScrollDown => {
                        agent_scroll = agent_scroll.saturating_sub(1);
                        continue;
                    }
                    Event::Key(_) | Event::Paste(_) => continue,
                    _ => {}
                }
            }
            match event {
                Event::Resize(columns, new_rows) => {
                    if selection_size == Some((columns, new_rows)) && selection.active() {
                        continue;
                    }
                    selection.discard();
                    above.reflow(columns as usize);
                    if history_view.active() {
                        history_view.refresh(
                            &[],
                            &self.observation_history_rows(&above, columns.saturating_sub(1) as usize),
                            columns.saturating_sub(1) as usize,
                            (new_rows as usize).saturating_sub(lines.len()),
                        );
                        screen.reflow();
                    } else if crate::terminal::screen_mode::is_fullscreen() {
                        let bottom = new_rows
                            .saturating_sub(lines.len() as u16)
                            .min(new_rows.saturating_sub(1));
                        let bottom = above.repaint_bottom(bottom, columns);
                        above.update_welcome(bottom as usize);
                        let mut out = crate::terminal_output::stderr_locked();
                        write!(
                            out,
                            "\x1b[?2026h{}\x1b[?2026l",
                            above.repaint(bottom, new_rows, columns)
                        )?;
                        out.flush()?;
                        screen = Screen::pinned();
                        screen.top = Some(bottom);
                    } else {
                        // In inline mode, let the terminal reflow lines above the
                        // composer instead of repainting from row 1 (which duplicates
                        // lines against Windows ConPTY scrollback).
                        screen.reflow();
                    }
                    // The terminal reflowed the prompt; the next draw places it
                    // on the last rows again.
                }
                Event::Mouse(mouse) => {
                    let page = (rows as usize).saturating_sub(lines.len());
                    let edge_drag = selection.can_scroll_with(page)
                        && mouse.kind == MouseEventKind::Drag(MouseButton::Left)
                        && (mouse.row == 0 || mouse.row as usize >= page.saturating_sub(1));
                    if selection.active() && !edge_drag {
                        if mouse.kind == MouseEventKind::Drag(MouseButton::Left) {
                            copy_click.event(mouse, None);
                            if selection.drag(mouse)? {
                                continue;
                            }
                        } else if selection.finish_drag(mouse)? {
                            continue;
                        }
                    }
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                        selection_size = Some((cols, rows));
                    }
                    let copy = if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
                        None
                    } else if history_view.active() {
                        history_view
                            .row_index(
                                mouse.row as usize,
                                (rows as usize).saturating_sub(lines.len()),
                            )
                            .and_then(|index| above.copy_presentation(index, width))
                    } else {
                        above.copy_at(
                            screen
                                .transcript_end
                                .unwrap_or(screen.top.unwrap_or(0) as usize)
                                as u16,
                            mouse.row,
                        )
                    };
                    if copy_click.event(mouse, copy) {
                        selection.clear()?;
                        continue;
                    }
                    let page = (rows as usize).saturating_sub(lines.len());
                    if selection.can_scroll_with(page)
                        && (matches!(
                            mouse.kind,
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        ) || mouse.kind == MouseEventKind::Drag(MouseButton::Left)
                            && (mouse.row == 0 || mouse.row as usize >= page.saturating_sub(1)))
                    {
                        if !selection.document() {
                            history_view.refresh(&[], &self.observation_history_rows(&above, width), width, page);
                            if let Some(top) = selection.promote(
                                history_view.document_rows(),
                                page,
                                history_view.header_rows(page),
                            ) {
                                history_view.open_at(top)?;
                            }
                        }
                        if selection.document() {
                            history_view.drag_scroll(
                                mouse.kind == MouseEventKind::ScrollUp || mouse.row == 0,
                                page,
                            );
                            let composer: Vec<String> =
                                lines.iter().map(|(text, _)| text.clone()).collect();
                            history_view.draw(&composer, input_row, cursor_col, (cols, rows))?;
                            selection.scroll_to(
                                history_view.top(),
                                page,
                                history_view.header_rows(page),
                                mouse,
                            )?;
                            continue;
                        }
                    }
                    if matches!(
                        mouse.kind,
                        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                    ) {
                        if !history_view.active() && mouse.kind == MouseEventKind::ScrollDown {
                            continue;
                        }
                        selection.clear()?;
                        pinned.expanded = false;
                        let was_active = history_view.active();
                        history_view.refresh(&[], &self.observation_history_rows(&above, width), width, page);
                        history_view.wheel(
                            mouse.kind == MouseEventKind::ScrollUp,
                            (rows as usize).saturating_sub(lines.len()),
                        )?;
                        if was_active && !history_view.active() {
                            repaint_main_viewport(&above, &mut screen, lines.len(), cols, rows)?;
                            screen.invalidated = true;
                        }
                        continue;
                    }
                    if history_view.active() {
                        let composer = lines
                            .iter()
                            .map(|(text, _)| text.clone())
                            .collect::<Vec<_>>();
                        let snapshot = history_view.screen_rows(rows as usize, &composer);
                        let selected = if (mouse.row as usize) >= history_view.header_rows(page)
                            && (mouse.row as usize) < page
                            || selection.active() && selection.document()
                        {
                            selection.document_event(
                                mouse,
                                history_view.document_rows(),
                                history_view.top(),
                                page,
                                history_view.header_rows(page),
                            )?
                        } else {
                            selection.screen_event(mouse, snapshot.clone())?
                        };
                        if let Some((characters, copied)) = selection.take_copy_feedback() {
                            selection_copy = Some((characters, copied));
                            selection_copy_at = Some(std::time::Instant::now());
                            continue;
                        }
                        if let Some(click) = selected {
                            if click.kind == MouseEventKind::Down(MouseButton::Left) {
                                if click.row as usize >= page && todo_preview.click(&snapshot, click.row) {
                                    continue;
                                }
                                if let Some(hit) = crate::terminal::live::agent_panel_hit(
                                    &snapshot,
                                    click.row as usize,
                                    agent_records.len(),
                                ) {
                                    match hit {
                                        crate::terminal::live::AgentPanelHit::Main => {
                                            if agent_detail.take().is_some() {
                                                history_view.invalidate();
                                                screen.invalidated = true;
                                            }
                                        }
                                        crate::terminal::live::AgentPanelHit::Agent(index) => {
                                            let id = agent_records[index].address.clone();
                                            if let Some(details) = &self.agent_details {
                                                agent_preview = details(&id);
                                            }
                                            agent_detail = Some(id);
                                            agent_scroll = 0;
                                        }
                                    }
                                    continue;
                                }
                                if (click.row as usize) < history_view.header_rows(page) {
                                    let row = above.expand_prompt(&pinned.text, width);
                                    history_view.refresh(&[], &self.observation_history_rows(&above, width), width, page);
                                    history_view.open_at(row)?;
                                    continue;
                                }
                                if let Some(index) = history_view.row_index(
                                    click.row as usize,
                                    (rows as usize).saturating_sub(lines.len()),
                                ) {
                                    if let Some(review) = above.review_presentation(index, width) {
                                        crate::terminal::file_review::show(
                                            review,
                                            &snapshot,
                                            &mut || read_editor_event(&mut input_reader),
                                        )?;
                                        screen.reflow();
                                    } else {
                                        above.click_presentation(index, width);
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    // The last pinned draw already placed the frame. A mouse
                    // event must not block the input stream on another DSR.
                    let origin = screen.top.unwrap_or_else(|| rows.saturating_sub(screen.height as u16));
                    let transcript_bottom = screen.transcript_end.unwrap_or(origin as usize) as u16;
                    let mut snapshot = above.screen(transcript_bottom, rows);
                    for (index, (text, _)) in screen.previous.iter().enumerate() {
                        if let Some(row) = snapshot.get_mut(origin as usize + index) {
                            *row = text.clone();
                        }
                    }
                    let event = selection.screen_event(mouse, snapshot.clone())?;
                    if let Some((characters, copied)) = selection.take_copy_feedback() {
                        selection_copy = Some((characters, copied));
                        selection_copy_at = Some(std::time::Instant::now());
                        continue;
                    }
                    let Some(mouse) = event else {
                        continue;
                    };
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                        if mouse.row >= origin && todo_preview.click(&snapshot, mouse.row) {
                            continue;
                        }
                        if let Some(hit) = crate::terminal::live::agent_panel_hit(
                            &snapshot,
                            mouse.row as usize,
                            agent_records.len(),
                        ) {
                            match hit {
                                crate::terminal::live::AgentPanelHit::Main => {
                                    if agent_detail.take().is_some() {
                                        history_view.invalidate();
                                        write!(
                                            crate::terminal_output::stderr(),
                                            "{}",
                                            above.repaint(
                                                screen
                                                    .transcript_end
                                                    .unwrap_or(screen.top.unwrap_or(0) as usize)
                                                    as u16,
                                                rows,
                                                cols
                                            )
                                        )?;
                                        crate::terminal_output::stderr().flush()?;
                                        screen.invalidated = true;
                                    }
                                }
                                crate::terminal::live::AgentPanelHit::Agent(index) => {
                                    let id = agent_records[index].address.clone();
                                    if let Some(details) = &self.agent_details {
                                        agent_preview = details(&id);
                                    }
                                    agent_detail = Some(id);
                                    agent_scroll = 0;
                                }
                            }
                            continue;
                        }
                    }
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && pinned.click(mouse.row)
                    {
                        pinned.expanded = false;
                        let row = above.expand_prompt(&pinned.text, width);
                        history_view.refresh(&[], &self.observation_history_rows(&above, width), width, page);
                        history_view.open_at(row)?;
                        continue;
                    }
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                        if let Some(id) = above.prompt_at(transcript_bottom, mouse.row) {
                            let row = above.expand_prompt_id(id, width);
                            history_view.refresh(&[], &self.observation_history_rows(&above, width), width, page);
                            history_view.open_at(row)?;
                            continue;
                        }
                        if let Some(review) = above.review_at(transcript_bottom, mouse.row) {
                            crate::terminal::file_review::show(review, &snapshot, &mut || {
                                read_editor_event(&mut input_reader)
                            })?;
                            screen.reflow();
                            continue;
                        }
                    }
                    // A click on a turn's closing line, such as a failure with
                    // its `/tasks show` command, selects and copies the line.
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && crate::terminal::mouse_selection::is_status_row(&snapshot, mouse.row)
                    {
                        selection.select_row(mouse.row, snapshot)?;
                        continue;
                    }
                    let toggled = (mouse.kind == MouseEventKind::Down(MouseButton::Left))
                        .then(|| above.toggle(transcript_bottom, mouse.row))
                        .flatten();
                    if let Some((start, lines)) = toggled {
                        // Redraw from the clicked tool result down, then the prompt.
                        let mut out = format!("\x1b[?25l\x1b[{};1H\x1b[J", start + 1);
                        for line in lines {
                            out.push_str(&line.text);
                            out.push_str("\r\n");
                            above.push_logged(line);
                        }
                        let mut stderr = crate::terminal_output::stderr_locked();
                        stderr.write_all(out.as_bytes())?;
                        stderr.flush()?;
                        screen = Screen::pinned();
                    } else if let Some(row) = mouse.row.checked_sub(origin.saturating_add(native_tool_rows as u16)) {
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && panel.toggle.is_some_and(|hit| {
                                hit.contains(row as usize, mouse.column as usize)
                            })
                        {
                            self.details.toggle();
                        } else if (row as usize) < panel_height {
                            match mouse.kind {
                                MouseEventKind::ScrollDown => {
                                    self.details.scroll_by(1, panel.viewport)
                                }
                                MouseEventKind::ScrollUp => {
                                    self.details.scroll_by(-1, panel.viewport)
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Event::Paste(value) => {
                    selection.clear()?;
                    if !history_view.active() {
                        screen.invalidated = true;
                    }
                    // A dragged or pasted image file shows as `[Image #N]`, as in the reference CLI.
                    match crate::images::pasted_path(&value) {
                        Some(path) => buffer.insert(&format!("{} ", crate::images::attach(path))),
                        None => copy_feedback = buffer.paste(&value),
                    }
                    selected = 0;
                    menu_hidden = false;
                }
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if selection.retained()
                        && key.modifiers.is_empty()
                        && key.code == KeyCode::Char('c')
                    {
                        if selection.copy_retained()? {
                            if let Some((characters, copied)) = selection.take_copy_feedback() {
                                selection_copy = Some((characters, copied));
                                selection_copy_at = Some(std::time::Instant::now());
                            }
                            continue;
                        }
                    }
                    selection.clear()?;
                    let key = match self.keybindings.resolve(key, &mut keybinding_pending) {
                        crate::keybindings::Resolution::Key(key) => key,
                        crate::keybindings::Resolution::Consumed => continue,
                    };
                    let matches_selected_command =
                        !items.is_empty() && text == entries[items[selected]].0;
                    if !keeps_overlay_in_place(
                        key,
                        buffer.chars.is_empty(),
                        !items.is_empty(),
                        matches_selected_command,
                        history_view.active(),
                        crate::terminal::scrollback::compact(),
                    ) {
                        command_overlay.clear_to(&mut crate::terminal_output::stderr_locked())?;
                    }
                    if crate::terminal::scrollback::compact_key(key) {
                        crate::terminal::scrollback::toggle_compact();
                        history_view.close()?;
                        repaint_main_viewport(&above, &mut screen, lines.len(), cols, rows)?;
                        continue;
                    }
                    let panel_scroll = self.details.expanded
                        && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown);
                    if !panel_scroll
                        && crate::terminal::transcript_pager::HistoryView::is_navigation(key)
                    {
                        let was_active = history_view.active();
                        let ctrl_end = key.code == KeyCode::End;
                        let page = (rows as usize).saturating_sub(lines.len());
                        history_view.refresh(
                            &[],
                            &self.observation_history_rows(&above, width),
                            width,
                            page,
                        );
                        history_view.navigate_buffered(
                            key,
                            page,
                            &mut input_reader,
                            &self.keybindings,
                        )?;
                        if !history_view.active() && (was_active || ctrl_end) {
                            repaint_main_viewport(&above, &mut screen, lines.len(), cols, rows)?;
                            screen.invalidated = true;
                        }
                        continue;
                    }
                    if history_view.active()
                        && !crate::terminal::scrollback::compact()
                        && key.code == KeyCode::Esc
                    {
                        history_view.close()?;
                        repaint_main_viewport(&above, &mut screen, lines.len(), cols, rows)?;
                        continue;
                    }
                    if crate::keybindings::is_cycle_permission(key) {
                        self.preserve_cycle_draft(&buffer);
                        screen.suspend()?;
                        return Ok(Some(crate::terminal::input::PromptEvent::CyclePermission));
                    }
                    let control = key.modifiers.contains(KeyModifiers::CONTROL);
                    if control && key.code == KeyCode::Char('l') {
                        repaint_main_viewport(&above, &mut screen, lines.len(), cols, rows)?;
                        screen.invalidated = true;
                        continue;
                    }
                    restored = false;
                    copy_feedback = None;
                    selection_copy = None;
                    selection_copy_at = None;
                    let killing = control && matches!(key.code, KeyCode::Char('u' | 'k'));
                    if killing {
                        let cut: String = if key.code == KeyCode::Char('u') {
                            buffer.chars[..buffer.cursor].iter().collect()
                        } else {
                            buffer.chars[buffer.cursor..].iter().collect()
                        };
                        if !cut.is_empty() {
                            *crate::terminal::killed() = cut;
                        }
                    }
                    kill_hint = killing && !crate::terminal::killed().is_empty();
                    // Shortcuts from the reference CLI's `?` panel.
                    if (control && matches!(key.code, KeyCode::Char('_' | '7' | '/' | '-')))
                        || key.code == KeyCode::Char('\x1f')
                    {
                        if let Some(previous) = undo.pop() {
                            buffer = previous;
                            last_state = buffer.clone();
                        }
                        continue;
                    }
                    if key.modifiers.contains(KeyModifiers::ALT)
                        && matches!(key.code, KeyCode::Char('>' | '<' | '.' | ','))
                    {
                        if let Some((_, steps)) = &self.effort_control {
                            let _ = steps.send(matches!(key.code, KeyCode::Char('>' | '.')));
                        }
                        continue;
                    }
                    if key.code == KeyCode::Char('p') && key.modifiers.contains(KeyModifiers::ALT) {
                        // alt+p opens the model picker, as in the reference CLI.
                        let model = "/model".to_owned();
                        screen.finish(&model, &prompt, &mut above)?;
                        return Ok(Some(crate::terminal::input::PromptEvent::Line(model)));
                    }
                    if control && key.code == KeyCode::Char('t') {
                        if self.observation_status.is_some() {
                            self.observation_todos_collapsed = !self.observation_todos_collapsed;
                        } else {
                            crate::terminal::TODOS_VISIBLE
                                .fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                        }
                        continue;
                    }
                    if control && key.code == KeyCode::Char('y') {
                        let killed = crate::terminal::killed().clone();
                        buffer.insert(&killed);
                        continue;
                    }
                    if control && key.code == KeyCode::Char('s') {
                        let mut stash = crate::terminal::stash();
                        if buffer.chars.is_empty() {
                            if let Some(text) = stash.0.take() {
                                buffer.set(&text);
                            }
                        } else {
                            *stash = (Some(buffer.text()), false);
                            buffer.set("");
                        }
                        continue;
                    }
                    if control && key.code == KeyCode::Char('g') {
                        screen.suspend()?;
                        let edited = edit_externally(&buffer.text())?;
                        buffer.set(&edited);
                        screen = Screen::pinned();
                        continue;
                    }
                    if control && key.code == KeyCode::Char('z') && cfg!(unix) {
                        screen.suspend()?;
                        suspend_process()?;
                        screen = Screen::pinned();
                        continue;
                    }
                    if key.code == KeyCode::Esc
                        && command_menu.is_empty()
                        && !buffer.chars.is_empty()
                        && !self.vim
                    {
                        if clear_esc
                            .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1))
                        {
                            buffer.set("");
                            clear_esc = None;
                        } else {
                            clear_esc = Some(std::time::Instant::now());
                        }
                        continue;
                    }
                    if key.code == KeyCode::Enter
                        && key.modifiers.is_empty()
                        && items.is_empty()
                        && buffer.cursor == buffer.chars.len()
                        && buffer.chars.last() == Some(&'\\')
                    {
                        // A trailing backslash continues on a new line.
                        buffer.delete(buffer.cursor - 1..buffer.cursor);
                        buffer.cursor = buffer.chars.len();
                        buffer.insert("\n");
                        continue;
                    }
                    if control && key.code == KeyCode::Char('c') {
                        screen.finish("", &prompt, &mut above)?;
                        return Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "Input cancelled",
                        ));
                    }
                    if control && key.code == KeyCode::Char('d') && buffer.chars.is_empty() {
                        screen.finish("", &prompt, &mut above)?;
                        return Ok(None);
                    }
                    if self.vim && !control {
                        if vim_normal.is_none()
                            && key.code == KeyCode::Esc
                            && command_menu.is_empty()
                            && !buffer.chars.is_empty()
                        {
                            vim_normal = Some(crate::terminal::vim::Normal::default());
                            crate::terminal::vim::leave_insert(&mut buffer.cursor);
                            continue;
                        }
                        if let (Some(normal), KeyCode::Char(ch)) = (vim_normal.as_mut(), key.code) {
                            use crate::terminal::vim::Outcome;
                            let outcome = normal.key(ch, &mut buffer.chars, &mut buffer.cursor);
                            if buffer.chars != last_state.chars {
                                buffer.pastes = Default::default();
                            }
                            match outcome {
                                Outcome::Insert => vim_normal = None,
                                Outcome::HistoryPrevious if history_pos > 0 => {
                                    if history_pos == self.history.len() {
                                        draft = buffer.text();
                                    }
                                    history_pos -= 1;
                                    buffer.set(&self.history[history_pos]);
                                }
                                Outcome::HistoryNext if history_pos < self.history.len() => {
                                    history_pos += 1;
                                    buffer.set(if history_pos == self.history.len() {
                                        &draft
                                    } else {
                                        &self.history[history_pos]
                                    });
                                }
                                _ => {}
                            }
                            continue;
                        }
                    }
                    if crate::images::is_image_paste_key(key) {
                        // Ctrl+V with an image on the clipboard attaches it as
                        // [Image #N]. Terminals that paste text themselves send
                        // bracketed paste instead; others pass the key on.
                        match crate::images::paste() {
                            Some(crate::images::Pasted::Image(placeholder)) => {
                                buffer.insert(&placeholder)
                            }
                            Some(crate::images::Pasted::Text(text)) => {
                                copy_feedback = buffer.paste(&text);
                            }
                            None => {}
                        }
                        continue;
                    }
                    if key.code == KeyCode::Char('?') && !control && buffer.chars.is_empty() {
                        // As in the reference CLI, `?` toggles the shortcuts panel
                        // below the input; any other key closes it.
                        shortcuts = !shortcuts;
                        continue;
                    }
                    shortcuts = false;
                    if control && key.code == KeyCode::Char('o') {
                        if (self.observation_status.is_some()
                            || crate::terminal::presentation::current().compact)
                            && self.details.entries.is_empty()
                        {
                            if let Some(lines) = self
                                .transcript_source
                                .as_ref()
                                .and_then(|source| source.details().ok())
                            {
                                self.transcript = lines;
                            }
                        }
                        if self.details.entries.is_empty() && !self.transcript.is_empty() {
                            // As in the reference CLI: a full-screen pager over the
                            // whole conversation; `[` prints it into scrollback.
                            let outcome = crate::terminal::transcript_pager::run(
                                &self.transcript,
                                &mut |timeout| {
                                    read_editor_event_with_timeout(&mut input_reader, timeout)
                                },
                            )?;
                            screen.invalidated = true;
                            self.transcript_printed = true;
                            if matches!(outcome, crate::terminal::transcript_pager::Outcome::Closed)
                            {
                                continue;
                            }
                            screen.finish("", "", &mut above)?;
                            let width = crate::terminal::size().0.saturating_sub(1) as usize;
                            let color = std::env::var_os("NO_COLOR").is_none();
                            let mut text = String::from("\x1b[?2026h");
                            for row in crate::terminal::transcript_pager::printed_rows(
                                &self.transcript,
                                width,
                                color,
                            ) {
                                text.push_str(&row);
                                text.push_str("\r\n");
                            }
                            text.push_str("\x1b[?2026l");
                            let mut out = crate::terminal_output::stderr();
                            out.write_all(text.as_bytes())?;
                            out.flush()?;
                            screen = Screen::pinned();
                            self.transcript_printed = true;
                        } else {
                            self.details.toggle();
                        }
                        continue;
                    }
                    if self.details.expanded
                        && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
                    {
                        let delta = crate::terminal::page_step(panel.viewport) as isize;
                        self.details.scroll_by(
                            if key.code == KeyCode::PageUp {
                                -delta
                            } else {
                                delta
                            },
                            panel.viewport,
                        );
                        continue;
                    }
                    if control && key.code == KeyCode::Char('r') {
                        selection.clear()?;
                        let background = covered_rows(&screen, &history_view, &above, &lines, rows);
                        let choice = crate::terminal::prompt_search::show(&background, &mut || {
                            read_editor_event_with_timeout(
                                &mut input_reader,
                                std::time::Duration::from_millis(25),
                            )
                        })?;
                        screen.invalidated = true;
                        if let Some(text) = choice {
                            buffer.set(&text);
                            history_pos = self.history.len();
                        }
                        continue;
                    }
                    if let Some(suggestion) = ghost
                        .as_ref()
                        .filter(|_| matches!(key.code, KeyCode::Tab | KeyCode::Right) && !control)
                    {
                        if self.suggestion.as_ref().is_some_and(|g| g.accept()) {
                            buffer.insert(suggestion);
                        }
                        self.suggestion = None;
                        continue;
                    }
                    if matches!(key.code, KeyCode::Char(_) | KeyCode::Enter) {
                        self.suggestion = None;
                    }
                    match key.code {
                        KeyCode::Enter
                            if key
                                .modifiers
                                .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
                        {
                            buffer.insert("\n")
                        }
                        // Works where the terminal keeps Alt+Enter for itself.
                        KeyCode::Char('j') if control => buffer.insert("\n"),
                        KeyCode::Tab | KeyCode::Enter
                            if !items.is_empty()
                                && (key.code == KeyCode::Tab
                                    || text != entries[items[selected]].0) =>
                        {
                            let choice = &entries[items[selected]].0;
                            if let Some(query) = &mention_query {
                                // Replace only the `@` word; keep the rest of the prompt.
                                let keep = text.len() - query.len() - 1;
                                buffer.set(&format!("{}{choice} ", &text[..keep]));
                            } else {
                                buffer.set(&format!("{choice} "));
                            }
                            menu_hidden = true;
                        }
                        KeyCode::Enter => {
                            if text.trim() == "/copy-session-id" {
                                if let Some((_, session)) = &self.subagent_context {
                                    // This local operation does not submit a prompt. Keep
                                    // the frame and terminal modes; only the input and
                                    // footer rows change, just like a mouse copy.
                                    copy_feedback = Some(
                                        crate::extended_commands::copy_session_id(session)
                                            .unwrap_or_else(|error| format!("{error:#}")),
                                    );
                                    buffer.set("");
                                    menu_hidden = true;
                                    continue;
                                }
                            }
                            if text.trim().is_empty() {
                                continue;
                            }
                            // Restore the main screen before clearing its composer.
                            // Otherwise dropping HistoryView restores a stale input frame.
                            history_view.close()?;
                            if crate::vault_panel::is_command(&text) {
                                screen.finish("", "", &mut above)?;
                                return Ok(Some(crate::terminal::input::PromptEvent::Line(text)));
                            }
                            if opens_panel(&text) {
                                screen.open_panel(&text, &mut above)?;
                                if history_pos < self.history.len() && !draft.is_empty() {
                                    self.pending_draft = draft;
                                }
                            } else if should_handoff_submit(&text) {
                                if !text.trim_start().starts_with('/') && above.remove_todo_footer() {
                                    let (cols, rows) = crate::terminal::size();
                                    let bottom = screen.transcript_end.or(screen.top.map(usize::from)).unwrap_or(0);
                                    if bottom > 0 {
                                        let mut out = crate::terminal_output::stderr_locked();
                                        out.write_all(above.repaint(bottom as u16, rows, cols).as_bytes())?;
                                    }
                                }
                                screen.finish_handoff(
                                    &text,
                                    &prompt,
                                    &footer_lines,
                                    width,
                                    &mut above,
                                )?;
                            } else {
                                screen.finish(&text, &prompt, &mut above)?;
                            }
                            crate::terminal::remember_line(&text);
                            if !text.trim().is_empty() {
                                self.after_command = text.trim_start().starts_with('/');
                            }
                            if !text.trim().is_empty() && self.history.last() != Some(&text) {
                                self.history.push(text.clone());
                            }
                            {
                                let mut stash = crate::terminal::stash();
                                stash.1 = stash.0.is_some();
                            }
                            return Ok(Some(crate::terminal::input::PromptEvent::Line(text)));
                        }
                        KeyCode::Esc if items.is_empty() && buffer.chars.is_empty() => {
                            if last_esc
                                .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1))
                            {
                                // As in the reference CLI, Esc Esc goes back to an earlier turn.
                                let rewind = "/rewind".to_owned();
                                screen.finish(&rewind, &prompt, &mut above)?;
                                return Ok(Some(crate::terminal::input::PromptEvent::Line(rewind)));
                            }
                            last_esc = Some(std::time::Instant::now());
                        }
                        KeyCode::Esc => menu_hidden = true,
                        KeyCode::Up if !items.is_empty() => {
                            selected = if selected == 0 {
                                items.len() - 1
                            } else {
                                selected - 1
                            }
                        }
                        KeyCode::Down if !items.is_empty() => {
                            selected = (selected + 1) % items.len()
                        }
                        KeyCode::Up | KeyCode::Down
                            if items.is_empty()
                                && vertical_move(
                                    &mut buffer,
                                    &prompt,
                                    key.code == KeyCode::Down,
                                ) => {}
                        KeyCode::Up => {
                            if history_pos == self.history.len() {
                                draft = buffer.text();
                            }
                            if history_pos > 0 {
                                history_pos -= 1;
                                buffer.set(&self.history[history_pos]);
                            }
                        }
                        KeyCode::Left if buffer.chars.is_empty() && items.is_empty() => {
                            if left_press
                                .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1))
                            {
                                let tasks = "/tasks".to_owned();
                                screen.open_panel(&tasks, &mut above)?;
                                return Ok(Some(crate::terminal::input::PromptEvent::Line(tasks)));
                            }
                            left_press = Some(std::time::Instant::now());
                        }
                        KeyCode::Down
                            if key.modifiers.is_empty()
                                && (self.shells + self.monitors + self.crons > 0 || !agents.is_empty())
                                && buffer.chars.is_empty()
                                && history_pos == self.history.len() =>
                        {
                            let tasks = "/tasks".to_owned();
                            screen.open_panel(&tasks, &mut above)?;
                            return Ok(Some(crate::terminal::input::PromptEvent::Line(tasks)));
                        }
                        KeyCode::Down => {
                            if history_pos < self.history.len() {
                                history_pos += 1;
                                buffer.set(if history_pos == self.history.len() {
                                    &draft
                                } else {
                                    &self.history[history_pos]
                                });
                            }
                        }
                        KeyCode::Left => buffer.cursor = buffer.cursor.saturating_sub(1),
                        KeyCode::Right => {
                            buffer.cursor = (buffer.cursor + 1).min(buffer.chars.len())
                        }
                        KeyCode::Home => buffer.cursor = 0,
                        KeyCode::End => buffer.cursor = buffer.chars.len(),
                        KeyCode::Backspace => {
                            if buffer.cursor > 0 {
                                buffer.cursor -= 1;
                                buffer.delete(buffer.cursor..buffer.cursor + 1);
                            }
                            selected = 0;
                            menu_hidden = false;
                        }
                        KeyCode::Delete => {
                            if buffer.cursor < buffer.chars.len() {
                                buffer.delete(buffer.cursor..buffer.cursor + 1);
                            }
                        }
                        KeyCode::Char('a') if control => buffer.cursor = 0,
                        KeyCode::Char('e') if control => buffer.cursor = buffer.chars.len(),
                        KeyCode::Char('u') if control => {
                            buffer.delete(0..buffer.cursor);
                            buffer.cursor = 0;
                        }
                        KeyCode::Char('k') if control => {
                            buffer.delete(buffer.cursor..buffer.chars.len())
                        }
                        KeyCode::Char(ch) if !control => {
                            buffer.insert(&ch.to_string());
                            selected = 0;
                            menu_hidden = false;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}
