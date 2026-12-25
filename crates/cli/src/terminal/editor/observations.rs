use super::*;

pub(super) fn write_notice(
    out: &mut impl Write,
    history: &mut crate::terminal::scrollback::Scrollback,
    notice: &str,
    width: usize,
) -> io::Result<()> {
    let safe: String = notice
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect();
    if history.needs_separator() {
        write!(out, "\r\n")?;
        history.push(String::new(), None);
    }
    for line in safe.lines() {
        for row in history.push_flow(line, "", "", width.max(1)) {
            write!(out, "{row}\r\n")?;
        }
    }
    Ok(())
}

pub(super) struct ObservedMarkdown {
    pub(super) segment: String,
    pub(super) markdown: crate::terminal::markdown::MarkdownStream,
    pub(super) started: bool,
}

impl ObservedMarkdown {
    pub(super) fn new(segment: String) -> Self {
        Self {
            segment,
            markdown: crate::terminal::markdown::MarkdownStream::new(
                std::env::var_os("NO_COLOR").is_none(),
            ),
            started: false,
        }
    }
}

/// Writes one rendered answer line like a live turn: the first non-empty row
/// carries `●`, later rows keep the answer's hanging indent. Blank rows are
/// separators, not the start of the answer.
pub(super) fn write_observed_answer_row(
    out: &mut impl Write,
    above: &mut crate::terminal::scrollback::Scrollback,
    stream: &mut ObservedMarkdown,
    rendered: &str,
    width: usize,
) -> io::Result<()> {
    if rendered.is_empty() {
        above.push(String::new(), None);
        write!(out, "\r\n")?;
        return Ok(());
    }
    if !stream.started && above.needs_separator() {
        above.push(String::new(), None);
        write!(out, "\r\n")?;
    }
    let first = if stream.started { "  " } else { "\u{25cf} " };
    stream.started = true;
    let indent = " ".repeat(2 + crate::terminal::markdown::hanging_indent(rendered));
    for row in above.push_flow(rendered, first, &indent, width.max(1)) {
        write!(out, "{row}\r\n")?;
    }
    Ok(())
}

/// A finished observed call becomes the same clickable block a foreground turn
/// writes, including its numbered header, disclosure and copy bindings.
pub(super) fn default_observed_tool(
    out: &mut impl Write,
    above: &mut crate::terminal::scrollback::Scrollback,
    tool: &crate::observe::ToolUpdate,
    workspace: Option<&std::path::Path>,
) -> io::Result<()> {
    use crate::terminal::{change_view, tool_view};
    let input: serde_json::Value = tool
        .input
        .as_deref()
        .and_then(|input| serde_json::from_str(input).ok())
        .unwrap_or_default();
    let change = matches!(
        tool.name.as_str(),
        "Write" | "Edit" | "MultiEdit" | "ApplyPatch"
    )
    .then(|| change_view::change_in_workspace(&tool.output, tool.is_error, workspace))
    .flatten()
    .filter(|lines| lines.len() > 1);
    let (short, full) = if let Some(lines) = change {
        tool_view::change_block(lines, tool.elapsed)
    } else {
        (
            tool_view::finished(
                &tool.name,
                &input,
                &tool.output,
                tool.is_error,
                tool.elapsed,
                workspace,
            ),
            tool_view::expanded_block(
                &tool.name,
                &input,
                &tool.output,
                tool.is_error,
                tool.elapsed,
                workspace,
            ),
        )
    };
    if above.needs_separator() {
        above.push(String::new(), None);
        write!(out, "\r\n")?;
    }
    let (id, rows) = above.tool_block(
        &tool_view::compact_label(&tool.name, &input),
        tool.is_error,
        tool_view::numbered(short, Some(tool.number)),
        tool_view::numbered(full, Some(tool.number)),
    );
    above.bind_stored_call(id, &tool.segment, &tool.id);
    above.bind_copy(
        id,
        tool_view::copy_command(&tool.name, &input),
        tool_view::result_text(&tool.output),
    );
    for row in rows {
        write!(out, "{row}\r\n")?;
        above.push(row, Some(id));
    }
    Ok(())
}

pub(super) fn write_observed_tool(
    out: &mut impl Write,
    above: &mut crate::terminal::scrollback::Scrollback,
    tool: &crate::observe::ToolUpdate,
    viewer: Option<&deepseek_code_core::db::session_store::SessionDb>,
    workspace: Option<&std::path::Path>,
) -> io::Result<()> {
    if !crate::terminal::presentation::current().compact && tool.name != "SendMessage" {
        return default_observed_tool(out, above, tool, workspace);
    }
    use crate::terminal::tool_view;
    let input: serde_json::Value = tool
        .input
        .as_deref()
        .and_then(|input| serde_json::from_str(input).ok())
        .unwrap_or_default();
    let display = tool_view::display_receipt(&tool.name, &tool.output, viewer);
    let short = tool_view::finished(&tool.name, &input, &display, tool.is_error, tool.elapsed, workspace);
    let full = tool_view::expanded_block(
        &tool.name,
        &input,
        &display,
        tool.is_error,
        tool.elapsed,
        workspace,
    );
    if above.needs_separator() {
        above.push(String::new(), None);
        write!(out, "\r\n")?;
    }
    let (id, rows) = above.tool_block(
        &tool_view::compact_label(&tool.name, &input),
        tool.is_error,
        tool_view::numbered(short, Some(tool.number)),
        tool_view::numbered(full, Some(tool.number)),
    );
    if let (Some(owner), Some(task)) = (
        viewer,
        tool_view::shell_receipt(&tool.name, &tool.output, tool.is_error),
    ) {
        above.bind_background(
            id,
            owner.scoped_stores().data_dir().to_owned(),
            owner.id().into(),
            task,
        );
    }
    above.bind_stored_call(id, &tool.segment, &tool.id);
    above.bind_copy(
        id,
        tool_view::copy_command(&tool.name, &input),
        tool_view::result_text(&tool.output),
    );
    for row in rows {
        write!(out, "{row}\r\n")?;
        above.push(row, Some(id));
    }
    Ok(())
}

/// Whether applying a batch writes rows above the composer. Status changes,
/// transcript refreshes and resets only update in-frame state, so they must not
/// close an open slash menu or history pager.
pub(super) fn observations_write_scrollback(messages: &[crate::terminal::input::ObservationMessage]) -> bool {
    messages.iter().any(|message| {
        matches!(message, crate::terminal::input::ObservationMessage::Updates(updates) if !updates.is_empty())
    })
}

/// A tool's historical input isn't necessarily the current list. Re-read the
/// session store once per batch that may have changed it, not on every frame.
pub(super) fn observations_refresh_todos(messages: &[crate::terminal::input::ObservationMessage]) -> bool {
    messages.iter().any(|message| {
        matches!(message, crate::terminal::input::ObservationMessage::Updates(updates) if updates.iter().any(|update| {
            matches!(update, crate::observe::Update::Tool(tool) if
                (tool.name == "TodoWrite" && !tool.is_error)
                    || (tool.name == "Bash" && crate::terminal::todos::from_bash(&tool.output).is_some()))
        }))
    })
}

impl PromptEditor {
    pub fn set_observations(
        &mut self,
        observations: std::sync::mpsc::Receiver<crate::terminal::input::ObservationMessage>,
    ) {
        self.observations = Some(observations);
    }
    /// Commits the open Markdown block before a tool result joins the
    /// transcript, matching the live turn's text/tool handoff. The segment's
    /// `started` flag survives, so later text never gets a second `●`.
    pub(super) fn finish_observed_stream(
        &mut self,
        segment: &str,
        out: &mut impl Write,
        above: &mut crate::terminal::scrollback::Scrollback,
        width: usize,
    ) -> io::Result<()> {
        let Some(stream) = self
            .observed_text
            .iter_mut()
            .find(|stream| stream.segment == segment)
        else {
            return Ok(());
        };
        for rendered in stream.markdown.finish() {
            write_observed_answer_row(out, above, stream, &rendered, width)?;
        }
        Ok(())
    }

    pub(super) fn observation_history_rows(
        &self,
        above: &crate::terminal::scrollback::Scrollback,
        width: usize,
    ) -> Vec<String> {
        let mut rows = above.welcome_lines();
        rows.extend(above.presentation());
        if let Some(status) = &self.observation_status {
            rows.extend(status.running_tools.iter().map(|line| clipped(line, width)));
        }
        rows
    }

    /// Applies already-finished read-only updates in publication order.
    pub(super) fn apply_observation(
        &mut self,
        message: crate::terminal::input::ObservationMessage,
        out: &mut impl Write,
        above: &mut crate::terminal::scrollback::Scrollback,
        width: usize,
    ) -> io::Result<()> {
        use crate::observe::Update;
        let mut out = out;
        match message {
            crate::terminal::input::ObservationMessage::Status(status) => {
                if self.observation_status.is_none() {
                    // Entering a new observation, not just changing its activity label.
                    self.observation_todos_collapsed = false;
                }
                self.observation_status = status;
            }
            crate::terminal::input::ObservationMessage::Reset => {
                self.observed_text.clear();
                self.observation_status = None;
            }
            crate::terminal::input::ObservationMessage::Transcript(lines) => {
                self.transcript = lines;
                self.transcript_printed = false;
            }
            crate::terminal::input::ObservationMessage::Updates(updates) => {
                for update in updates {
                    match update {
                        Update::Text { segment, lines } => {
                            let index = match self
                                .observed_text
                                .iter()
                                .position(|stream| stream.segment == segment)
                            {
                                Some(index) => index,
                                None => {
                                    self.observed_text.push(ObservedMarkdown::new(segment));
                                    self.observed_text.len() - 1
                                }
                            };
                            let stream = &mut self.observed_text[index];
                            stream.markdown.set_width(width.saturating_sub(2));
                            for raw in lines {
                                for rendered in stream.markdown.line(&raw) {
                                    write_observed_answer_row(
                                        &mut out,
                                        above,
                                        stream,
                                        &rendered,
                                        width,
                                    )?;
                                }
                            }
                            // A fenced code block or table may continue in the
                            // next poll; committing it now would close it early
                            // and drop the continuation's context. Anything else
                            // streams immediately so a paragraph that arrives one
                            // line per poll still reads as progress.
                            if !stream.markdown.has_open_multiline_block() {
                                for rendered in stream.markdown.finish() {
                                    write_observed_answer_row(
                                        &mut out,
                                        above,
                                        stream,
                                        &rendered,
                                        width,
                                    )?;
                                }
                            }
                        }
                        Update::Tool(tool) => {
                            self.finish_observed_stream(&tool.segment, &mut out, above, width)?;
                            write_observed_tool(
                                &mut out,
                                above,
                                &tool,
                                self.subagent_context
                                    .as_ref()
                                    .and_then(|(context, id)| context.db.open_session(id).ok())
                                    .as_ref(),
                                self.workspace.as_deref(),
                            )?;
                        }
                        Update::Notice(text) => {
                            write_notice(&mut out, above, &text, width)?;
                        }
                        Update::Prompt(text) => {
                            crate::terminal::prompt_display::write_recorded(
                                &mut out, above, &text, width, true,
                            )?;
                        }
                        Update::Finish => {
                            for mut stream in std::mem::take(&mut self.observed_text) {
                                for rendered in stream.markdown.finish() {
                                    write_observed_answer_row(
                                        &mut out,
                                        above,
                                        &mut stream,
                                        &rendered,
                                        width,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
