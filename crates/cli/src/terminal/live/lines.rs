use super::*;

pub(super) fn clip(text: &str, width: usize) -> String {
    crate::terminal::input::editor::clipped(text, width)
}
pub(super) fn terminal_text(text: &str) -> String {
    sanitize_inspection_text(text).replace('\n', "\r\n")
}

pub(super) fn sanitize_inspection_text(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
        .collect::<String>()
        .replace('\t', "    ")
}
/// One row per waiting message, so several of them and the running calls fit.
pub(super) fn queued_rows(queued: &[String], width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    rows.extend(queued.iter().map(|text| clip(
        &format!("{} {}", crate::terminal::prompt_glyph(), terminal_text(text).replace('\n', " ")),
        width,
    )));
    rows.push(clip("  \u{23bf}  Queued \u{b7} ctrl+x ctrl+s to send now", width));
    rows
}

/// The input box grows with its text up to this height, then scrolls.
pub(super) const MAX_DRAFT_ROWS: usize = 8;

pub(super) fn content_budget(height: u16) -> usize {
    (height as usize).saturating_sub(10).clamp(2, 8)
}

/// Hit targets are relative to the rendered rows, not the (possibly clipped or
/// blinking) text. History uses document rows; inline mode uses frame rows.
#[derive(Default)]
pub(super) struct ShellRows {
    pub(super) commands: Vec<(std::ops::Range<usize>, String)>,
    pub(super) output: std::ops::Range<usize>,
}

impl ShellRows {
    pub(super) fn shift(&mut self, add: usize, removed: usize) {
        for rows in self
            .commands
            .iter_mut()
            .map(|(rows, _)| rows)
            .chain([&mut self.output])
        {
            rows.start = (rows.start + add).saturating_sub(removed);
            rows.end = (rows.end + add).saturating_sub(removed);
        }
    }

    pub(super) fn click(&self, state: &mut State, row: usize) -> bool {
        if let Some((_, id)) = self.commands.iter().find(|(rows, _)| rows.contains(&row)) {
            if !state.shell_commands.contains_key(id) {
                return false;
            }
            state.inspected_shell =
                (state.inspected_shell.as_ref() != Some(id)).then(|| id.clone());
            return true;
        }
        if self.output.contains(&row) && state.running_command() {
            state.shell_expanded = !state.shell_expanded;
            return true;
        }
        false
    }
}

pub(super) fn command_rows(rows: &mut Vec<String>, state: &State, call: &Running, width: usize, color: bool) {
    if let Some(lines) = state.shell_commands.get(&call.id) {
        if state.inspected_shell.as_ref() == Some(&call.id) {
            for line in lines {
                rows.extend(crate::terminal::markdown::wrap_styled(
                    &change_view::render(line, usize::MAX, color),
                    "",
                    "",
                    width,
                ));
            }
        } else {
            let header =
                change_view::disclosure_header(call.header.clone(), change_view::EXPAND_HINT);
            rows.push(change_view::render(&header, width, color));
        }
    } else {
        rows.push(change_view::render(&call.header, width, color));
    }
}

/// Calls in progress in their transcript form: `○ #2 Bash(ls)` over
/// `⎿  Running…`. A shell command adds the Ctrl+B hint and, once clicked,
/// its latest output. Command disclosure is independent of the output toggle.
pub(super) fn running_lines(
    state: &State,
    width: usize,
    budget: usize,
    color: bool,
    room: usize,
    first_header_logged: bool,
) -> (Vec<String>, ShellRows) {
    let mut rows = Vec::new();
    let mut hits = ShellRows::default();
    if crate::terminal::presentation::current().compact {
        for (index, call) in state.running.iter().enumerate() {
            if state.shell_commands.contains_key(&call.id) {
                let first = rows.len();
                command_rows(&mut rows, state, call, width, color);
                if state.inspected_shell.as_deref() == Some(call.id.as_str()) {
                    if let Some((root, session)) = &state.shell_context {
                        if let Ok(output) =
                            deepseek_code_core::tools::background_shell::foreground_call_output(
                                root, session, &call.id,
                            )
                        {
                            let output = terminal_text(&output);
                            let out_lines: Vec<_> = output
                                .trim_end()
                                .lines()
                                .map(|row| format!("  {}", clip(row, width.saturating_sub(2))))
                                .collect();
                            let out_room = room.saturating_sub(rows.len() + 1).min(budget.max(4));
                            rows.extend(
                                out_lines
                                    .iter()
                                    .skip(out_lines.len().saturating_sub(out_room))
                                    .cloned(),
                            );
                        }
                    }
                    rows.push(change_view::render(
                        &change_view::muted("  (click to collapse)"),
                        width,
                        color,
                    ));
                }
                hits.commands.push((first..rows.len(), call.id.clone()));
                if !matches!(call.execution, Execution::Running(_)) {
                    rows.push(change_view::render(&call.execution.status(), width, color));
                }
            } else if call.shell {
                if index != 0 || !first_header_logged {
                    rows.push(change_view::render(&call.header, width, color));
                }
                rows.push(change_view::render(&call.execution.status(), width, color));
            }
        }
        return (rows, hits);
    }
    let foreground = state.active_command();
    let calls = &state.running[..];
    // Reserve one header/status pair per call before spending rows on gaps,
    // output or the background hint. If the screen is too short, omit whole calls.
    let required = (2 * calls.len()).saturating_sub(usize::from(first_header_logged));
    let (calls, first_header_logged) = if required <= room {
        (calls, first_header_logged)
    } else {
        let count = room / 2;
        let tail = calls.len() - count;
        let start = foreground
            .and_then(|active| calls.iter().position(|call| call.id == active.id))
            .unwrap_or(tail)
            .min(tail);
        (&calls[start..start + count], false)
    };
    let needed = (2 * calls.len()).saturating_sub(usize::from(first_header_logged));
    let hint = foreground.is_some_and(|call| {
        matches!(call.execution, Execution::Running(start) if start.elapsed() >= Duration::from_secs(3))
    });
    let gaps = needed + calls.len().saturating_sub(1) + usize::from(hint) <= room;
    for (index, call) in calls.iter().enumerate() {
        if index > 0 && gaps {
            rows.push(String::new());
        }
        if index != 0 || !first_header_logged {
            let first = rows.len();
            command_rows(&mut rows, state, call, width, color);
            if state.shell_commands.contains_key(&call.id) {
                if state.inspected_shell.as_ref() == Some(&call.id) {
                    rows.push(change_view::render(
                        &change_view::muted("     (click to collapse)"),
                        width,
                        color,
                    ));
                }
                hits.commands.push((first..rows.len(), call.id.clone()));
            }
        }
        let first = rows.len();
        rows.push(change_view::render(&call.execution.status(), width, color));
        if !foreground.is_some_and(|active| active.id == call.id) {
            continue;
        }
        let reserved = (calls.len() - index - 1) * (2 + usize::from(gaps));
        if state.shell_expanded {
            let output = state
                .shell_context
                .as_ref()
                .map(|(root, session)| {
                    deepseek_code_core::tools::background_shell::foreground_call_output(
                        root, session, &call.id,
                    )
                    .unwrap_or_else(|error| format!("Could not read output: {error}"))
                })
                .unwrap_or_default();
            let output = terminal_text(&output);
            let lines: Vec<_> = output.trim_end().lines().map(|row| clip(row, width.saturating_sub(5))).collect();
            let output_room = room.saturating_sub(rows.len() + reserved + usize::from(hint));
            if lines.is_empty() {
                if output_room > 0 {
                    rows.push("     Waiting for command output\u{2026}".into());
                }
            } else {
                let room = budget.min(output_room);
                rows.extend(lines.iter().skip(lines.len().saturating_sub(room)).map(|row| format!("     {row}")));
            }
        }
        // A long command can continue in the background, as in the reference CLI.
        if hint && rows.len() + reserved < room {
            let hint = if state.shell_expanded { "     Ctrl+B to run in background \u{b7} click to hide output" } else { "     Ctrl+B to run in background \u{b7} click to show output" };
            rows.push(if color { change_view::render(&change_view::muted(hint), width, true) } else { clip(hint, width) });
        }
        hits.output = first..rows.len();
    }
    (rows, hits)
}
/// Ticks of 120 ms for which the marker of a running call stays on, then off.
pub(super) const BLINK_TICKS: usize = 5;

/// Draws the marker of running calls as a blinking `●`. The stored header keeps
/// `○`, so nothing that reads the transcript sees the blinking.
pub(super) fn blink_markers(rows: &mut [String], frame: usize) {
    let mark = if (frame / BLINK_TICKS).is_multiple_of(2) { "\u{25cf}" } else { " " };
    for row in rows {
        if crate::terminal::markdown::plain_rendered(row).starts_with(change_view::RUNNING_MARKER) {
            *row = row.replacen('\u{25cb}', mark, 1);
        }
    }
}

pub(super) fn detail_heading(
    running: &std::collections::HashSet<&str>,
    id: &str,
    title: &str,
) -> change_view::Line {
    let marker = if running.contains(id) {
        change_view::RUNNING_MARKER
    } else {
        change_view::FINISHED_MARKER
    };
    change_view::heading(&format!("{marker}{title}"))
}

pub(super) fn inspected_command(state: &State, id: &str) -> Option<String> {
    let mut text = change_view::plain(state.shell_commands.get(id)?);
    if let Some((root, session)) = &state.shell_context {
        if let Ok(output) =
            deepseek_code_core::tools::background_shell::foreground_call_output(root, session, id)
        {
            if !output.is_empty() {
                text.push_str("\n\n");
                text.push_str(&crate::terminal::tool_view::plain_terminal_text(&output));
            }
        }
    }
    Some(sanitize_inspection_text(&text))
}

/// Return complete display rows with their original UTF-8 byte endpoints.
/// Rows break after the last space that fits; a space reaching the edge
/// starts the next row, and a word longer than a row breaks at the edge.
pub(super) fn visual_lines(text: &str, width: usize) -> Vec<(String, usize)> {
    let width = width.max(1);
    let mut result = Vec::new();
    let mut start = 0;
    let mut cells = 0;
    // Byte offset just after the row's last space and the cells up to it.
    let mut space: Option<(usize, usize)> = None;
    for (index, ch) in text.char_indices() {
        let size = ch.width().unwrap_or(0);
        if cells + size > width && index > start {
            let (at, before) = match space.take() {
                Some(split) if ch != ' ' => split,
                _ => (index, cells),
            };
            result.push((text[start..at].to_owned(), at));
            cells -= before;
            start = at;
        }
        cells += size;
        if ch == ' ' {
            space = Some((index + 1, cells));
        }
    }
    result.push((text[start..].to_owned(), text.len()));
    result
}
/// The answer prefix of a streamed row: `● ` opens a block, later rows indent.
pub(super) fn answer_prefix(state: &State, row: usize) -> &'static str {
    if row == 0 && state.block_start { "\u{25cf} " } else { "  " }
}
pub(super) fn streamed_rows(state: &State, width: usize, budget: usize) -> Vec<String> {
    let rendered = state
        .markdown
        .preview(&state.partial, width.saturating_sub(3));
    let rows: Vec<String> = rendered
        .iter()
        .flat_map(|line| crate::terminal::markdown::wrap_styled(line, "", "", width.saturating_sub(2)))
        .collect();
    let first = rows.len().saturating_sub(budget);
    rows.into_iter()
        .enumerate()
        .skip(first)
        .map(|(index, line)| {
            if line.is_empty() {
                line
            } else {
                format!("{}{line}", answer_prefix(state, index))
            }
        })
        .collect()
}

pub(super) fn show_piece(state: &mut State, screen: &mut Frame, piece: pacer::Piece) -> io::Result<()> {
    match piece {
        pacer::Piece::Text(text) => {
            flush_notices(state, screen)?;
            stream_text(state, screen, &text);
        }
        pacer::Piece::Thinking(text, role) => {
            state.set_phase(Phase::Thinking);
            let now = Instant::now();
            if state.thinking_span.is_none() {
                finish_group(state, screen);
                finish_answer(state, screen);
                screen.separate_block();
                state.thinking_preview.clear();
                state.thinking_role = role;
            }
            state.thinking_span = Some((state.thinking_span.map_or(now, |span| span.0), now));
            state.thinking_preview.push_str(&text);
            state.append_thinking(&text);
        }
    }
    Ok(())
}

pub(super) fn stream_text(state: &mut State, screen: &mut Frame, text: &str) {
    finish_group(state, screen);
    if state.thinking_span.is_some() {
        finish_answer(state, screen);
        finish_thought(state, screen);
    }
    if state.block_start && state.partial.is_empty() && !text.is_empty() { screen.separate_block(); }
    state.generated_characters = state.generated_characters.saturating_add(text.chars().count());
    if matches!(state.phase, Phase::Thinking | Phase::Sending) {
        state.set_phase(Phase::Idle);
        state.activity = "Composing".into();
        state.activity_started = Instant::now();
    }
    state.partial.push_str(text);
    while let Some(index) = state.partial.find('\n') {
        let line = state.partial[..index].to_owned();
        state.partial.drain(..index + 1);
        emit_text_line(state, screen, &line);
    }
}

/// Logs one finished answer line through the Markdown renderer. The first
/// line of an answer block gets the reference CLI's `●`, later lines indent.
pub(super) fn emit_text_line(state: &mut State, screen: &mut Frame, line: &str) {
    state.markdown.set_width((crate::terminal::size().0 as usize).saturating_sub(3));
    for rendered in state.markdown.line(line) {
        log_answer_line(state, screen, &rendered);
    }
}

pub(super) fn log_answer_line(state: &mut State, screen: &mut Frame, rendered: &str) {
    if rendered.is_empty() {
        screen.log_rendered("");
        return;
    }
    if state.block_start && screen.scrollback.needs_separator() { screen.log_rendered(""); }
    let first = if std::mem::take(&mut state.block_start) { "\u{25cf} " } else { "  " };
    // Wrap at word boundaries with the answer's indent instead of letting the
    // terminal break words at the edge.
    let width = (crate::terminal::size().0 as usize).saturating_sub(1);
    let indent = " ".repeat(2 + crate::terminal::markdown::hanging_indent(rendered));
    screen.logged.push((None, format!("{first}{rendered}")));
    for row in screen.scrollback.push_flow(rendered, first, &indent, width) {
        screen.logs.push((row, 1));
    }
}

/// Writes the folded read-only calls as their final summary line.
pub(super) fn finish_group(state: &mut State, screen: &mut Frame) {
    let Some(group) = state.group.take() else {
        return;
    };
    if group.calls.is_empty() {
        return;
    }
    screen.separate_block();
    let kinds: Vec<Gathering> = group.calls.iter().map(|call| call.1).collect();
    let summary = crate::terminal::tool_view::gathering_summary(&kinds, false);
    let line = format!("  {}", capitalized(&summary));
    if std::env::var_os("NO_COLOR").is_some() {
        let _ = screen.log(&line);
    } else {
        screen.log_rendered(&change_view::render(&change_view::muted(&line), usize::MAX, true));
    }
}
pub(super) fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}
/// Reasoning while it streams, as in the reference CLI: `● Thinking for 2s…`
/// and the latest reasoning as one paragraph under `⎿`.
pub(super) fn thinking_lines(state: &State, width: usize, budget: usize) -> Vec<String> {
    let seconds = state.thinking_span.map_or(0, |(first, _)| first.elapsed().as_secs()).max(1);
    let verb = state
        .thinking_role
        .map_or("Thinking".to_owned(), |role| format!("{role} thinking"));
    let mut lines = vec![format!("\u{25cf} {verb} for {seconds}s\u{2026}")];
    let text = terminal_text(&state.thinking_preview).split_whitespace().collect::<Vec<_>>().join(" ");
    let rows: Vec<String> = visual_lines(&text, width.saturating_sub(5).max(1)).into_iter().map(|(row, _)| row.trim().to_owned()).collect();
    let skip = rows.len().saturating_sub(budget.saturating_sub(1).max(1));
    for (index, row) in rows.into_iter().skip(skip).enumerate() {
        let prefix = if index == 0 { "  \u{23bf}  " } else { "     " };
        lines.push(format!("{prefix}{row}"));
    }
    lines
}
/// The folded calls while they run: the summary and the latest call.
pub(super) fn group_lines(group: &Group, width: usize) -> Vec<String> {
    let kinds: Vec<Gathering> = group.calls.iter().map(|call| call.1).collect();
    let running = group.calls.iter().any(|call| !call.2);
    let summary = capitalized(&crate::terminal::tool_view::gathering_summary(&kinds, running));
    vec![
        clip(&format!("  {summary}"), width),
        clip(&format!("  \u{23bf}  {}", group.hint), width),
    ]
}
pub(super) fn group_call(state: &mut State, id: String, kind: Gathering, label: String, step: GroupStep) {
    if step == GroupStep::Failed {
        // A failed call is printed on its own with its error.
        if let Some(group) = &mut state.group {
            group.calls.retain(|call| call.0 != id);
        }
        return;
    }
    let group = state.group.get_or_insert_with(|| Group {
        calls: Vec::new(),
        hint: String::new(),
    });
    let done = step == GroupStep::Done;
    match group.calls.iter_mut().find(|call| call.0 == id) {
        Some(call) => call.2 |= done,
        None => group.calls.push((id, kind, done)),
    }
    group.hint = label;
}

/// Ends the current answer block before tool output, notices or the footer.
pub(super) fn finish_text(state: &mut State, screen: &mut Frame) {
    finish_group(state, screen);
    finish_answer(state, screen);
    finish_thought(state, screen);
}
/// Clear reasoning timing without adding a completed-thought transcript row.
pub(super) fn finish_thought(state: &mut State, screen: &mut Frame) {
    let Some((first, last)) = state.thinking_span.take() else { return; };
    let text = std::mem::take(&mut state.thinking_preview);
    if text.trim().is_empty() { return; }
    let (short, full) = crate::terminal::tool_view::thought(
        &text,
        Some(last.duration_since(first).as_secs().max(1)),
        state.thinking_role,
    );
    screen.log_block(short, full);
}
/// Writes the streamed answer so far; the text before folded calls keeps its
/// own block, as in the reference CLI.
pub(super) fn finish_answer(state: &mut State, screen: &mut Frame) {
    if !state.partial.is_empty() {
        let line = std::mem::take(&mut state.partial);
        emit_text_line(state, screen, &line);
    }
    state.markdown.set_width((crate::terminal::size().0 as usize).saturating_sub(3));
    for rendered in state.markdown.finish() {
        log_answer_line(state, screen, &rendered);
    }
    state.block_start = true;
}
