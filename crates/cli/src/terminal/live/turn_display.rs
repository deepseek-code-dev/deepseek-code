use super::*;

/// Resolves the data directory root from a keybindings path in both layout v2
/// (`<data_dir>/config/keybindings.json`) and flat test fixtures (`<dir>/keys.json`).
pub(super) fn tips_data_dir(keybindings: &std::path::Path) -> Option<&std::path::Path> {
    let parent = keybindings.parent()?;
    if parent.file_name().is_some_and(|name| name == "config") {
        parent.parent()
    } else {
        Some(parent)
    }
}

/// Unified API: exactly one of the live actor and legacy progress writes output.
pub struct TurnDisplay {
    pub(super) running_title: Option<crate::terminal::title::RunningTitle>,
    pub(super) viewer: Option<deepseek_code_core::db::session_store::SessionDb>,
    pub(super) workspace: Option<std::path::PathBuf>,
    pub live: Option<LiveTurn>,
    pub(super) hooks: std::collections::BTreeMap<String, String>,
    pub(super) fallback: crate::terminal::progress::TurnProgress,
    pub(super) tools: std::collections::HashMap<String, (Instant, String)>,
    pub(super) tool_titles: std::collections::HashMap<String, String>,
    pub(super) finished: std::collections::HashMap<String, (String, Value, [u8; 32], bool)>,
    /// The input seen when each call started, kept for the whole turn so a
    /// legacy/mirrored completion without input never erases the richer start.
    pub(super) started_inputs: std::collections::HashMap<String, Value>,
    /// Lines added and removed per file this turn, for the closing summary.
    pub(super) changes: std::collections::BTreeMap<String, (u64, u64)>,
    pub(super) change_details: std::collections::BTreeMap<String, Vec<change_view::Line>>,
    /// The session-wide numbers of this turn's shell commands.
    pub(super) numbers: std::collections::HashMap<String, usize>,
    /// Whose model calls are running, in a Checkpoint session.
    pub(super) role: Option<crate::terminal::tool_view::Role>,
    /// Who made each of this turn's calls.
    pub(super) roles: std::collections::HashMap<String, crate::terminal::tool_view::Role>,
    /// Notices recorded so tests can assert rendering without a terminal.
    #[cfg(test)]
    pub(super) notices: Vec<String>,
    /// Keep background output outside a running compaction's report.
    pub(super) deferred_background: Option<Vec<String>>,
}
impl TurnDisplay {
    pub fn new(
        interactive: bool,
        mode: &str,
        keybindings: &std::path::Path,
        history: Vec<String>,
    ) -> anyhow::Result<Self> {
        Self::new_with_initial(
            interactive,
            mode,
            keybindings,
            history,
            tips_data_dir(keybindings),
            None,
            None,
        )
    }

    pub fn new_with_initial(
        interactive: bool,
        mode: &str,
        keybindings: &std::path::Path,
        history: Vec<String>,
        data_dir: Option<&std::path::Path>,
        model_label: Option<String>,
        pinned_prompt: Option<String>,
    ) -> anyhow::Result<Self> {
        Self::new_with_cancel(interactive, mode, keybindings, history, data_dir, model_label, pinned_prompt, None)
    }

    pub(crate) fn new_with_cancel(
        interactive: bool,
        mode: &str,
        keybindings: &std::path::Path,
        history: Vec<String>,
        data_dir: Option<&std::path::Path>,
        model_label: Option<String>,
        pinned_prompt: Option<String>,
        on_cancel: Option<CancelAtInput>,
    ) -> anyhow::Result<Self> {
        Self::new_with_status_bar(
            interactive,
            mode,
            keybindings,
            history,
            data_dir,
            model_label,
            None,
            pinned_prompt,
            on_cancel,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_status_bar(
        interactive: bool,
        mode: &str,
        keybindings: &std::path::Path,
        history: Vec<String>,
        data_dir: Option<&std::path::Path>,
        model_label: Option<String>,
        initial_status_bar: Option<crate::terminal::status_bar::StatusBarData>,
        pinned_prompt: Option<String>,
        on_cancel: Option<CancelAtInput>,
    ) -> anyhow::Result<Self> {
        let live = if interactive {
            LiveTurn::start_with_initial(
                mode,
                crate::keybindings::load(keybindings)?,
                history,
                data_dir
                    .or_else(|| tips_data_dir(keybindings))
                    .and_then(crate::terminal::tips::next),
                model_label,
                initial_status_bar,
                pinned_prompt,
                on_cancel,
            )
        } else {
            None
        };
        let mut fallback = crate::terminal::progress::TurnProgress::new(interactive && live.is_none());
        fallback.set_permission_mode(mode);
        Ok(Self {
            running_title: interactive.then(crate::terminal::title::RunningTitle::new),
            workspace: None,
            viewer: None,
            live,
            hooks: Default::default(),
            fallback,
            tools: Default::default(),
            tool_titles: Default::default(),
            finished: Default::default(),
            started_inputs: Default::default(),
            changes: Default::default(),
            change_details: Default::default(),
            numbers: Default::default(),
            role: None,
            roles: Default::default(),
            #[cfg(test)]
            notices: Vec::new(),
            deferred_background: None,
        })
    }
    pub fn restore_numbers(&mut self, session: &crate::session::Session) -> anyhow::Result<()> {
        self.restore_session_numbers(&session.selected_session()?)
    }

    pub(crate) fn restore_session_numbers(&mut self, selected: &deepseek_code_core::db::session_store::SessionDb) -> anyhow::Result<()> {
        self.numbers = selected.read(|history| {
            let mut numbers = std::collections::HashMap::new();
            let mut next = 0usize;
            for message in history.messages()? {
                for tool in history.tools(&message.id)? {
                    // Count every saved row, not just distinct map keys: old
                    // records may repeat a raw provider id across messages, and
                    // a later live call must not reuse an already shown number.
                    next += 1;
                    let id = tool.id.strip_prefix(&format!("{}:", message.id)).unwrap_or(&tool.id).to_owned();
                    let key = if numbers.contains_key(&id) { tool.id.clone() } else { id };
                    numbers.insert(key, next);
                }
            }
            Ok(numbers)
        })?;
        self.fallback.restore_numbers(self.numbers.clone());
        Ok(())
    }
    pub fn is_live(&self) -> bool {
        self.live.is_some()
    }
    #[cfg(test)]
    pub fn set_shell_context(&self, root: &std::path::Path, session: &str) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::ShellContext(
                root.to_path_buf(),
                session.to_owned(),
                deepseek_code_core::db::session_store::Stores::open(root)
                    .ok()
                    .and_then(|s| s.open_session(session).ok()),
                None,
            ));
        }
    }
    pub(crate) fn set_panel_client(&self, client: tasks_panel::Client) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::PanelClient(client));
        }
    }
    pub fn set_session_context(
        &mut self,
        selected: &crate::session::Session,
        execution: deepseek_code_core::db::session_store::SessionDb,
    ) {
        self.set_panel_client(tasks_panel::Client::new(selected, None));
        self.set_execution_context(
            &selected.paths.data_dir,
            execution,
            Some(selected.background_counts()),
        );
    }
    /// The execution shard behind shell notices and tool receipts, plus the
    /// selected session's background counts when a session is attached.
    pub fn set_execution_context(
        &mut self,
        root: &std::path::Path,
        execution: deepseek_code_core::db::session_store::SessionDb,
        counts: Option<crate::background_commands::BackgroundCounts>,
    ) {
        self.viewer = Some(execution.clone());
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::ShellContext(
                root.to_owned(),
                execution.id().into(),
                Some(execution),
                counts,
            ));
        }
    }
    pub fn with_workspace(mut self, workspace: &std::path::Path) -> Self {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::Workspace(workspace.to_owned()));
        }
        self.workspace = Some(workspace.to_owned());
        self.fallback.set_workspace(workspace);
        self
    }
    pub fn set_status_bar(&self, data: crate::terminal::status_bar::StatusBarData) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::StatusBar(data));
        }
    }
    pub fn update_context_usage(&self, used: u64) {
        if let Some(live) = &self.live {
            live.context_usage(used);
        }
    }
    pub fn set_permission_mode(&mut self, mode: &str) {
        if let Some(live) = &self.live { live.permission_mode(mode); }
        self.fallback.set_permission_mode(mode);
    }
    pub fn set_activity(&mut self, text: &str) {
        if let Some(live) = &self.live {
            live.activity(text);
        } else {
            self.fallback.set_activity(text);
        }
    }
    pub fn hook_progress(&mut self, id: &str, message: Option<&str>) {
        if let Some(message) = message { self.hooks.insert(id.into(), message.into()); }
        else { self.hooks.remove(id); }
        self.render_hooks();
    }
    pub fn hook_snapshot(&mut self, hooks: Vec<(String, String)>) {
        self.hooks = hooks.into_iter().collect();
        self.render_hooks();
    }
    pub(super) fn render_hooks(&mut self) {
        let message = crate::terminal::progress::compaction::hook_label(self.hooks.values().map(String::as_str));
        if let Some(live) = &self.live { let _ = live.updates.send(Update::HookActivity(message)); }
        else { self.fallback.hook_activity(message); }
    }
    pub(super) fn phase(&self, phase: Phase) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::Phase(phase));
        }
    }
    pub fn sending(&self) {
        self.phase(Phase::Sending);
    }
    pub fn response_started(&mut self) {
        self.phase(Phase::Idle);
        self.set_activity("Composing");
    }
    pub fn request_attempt(&mut self, event: &Value) {
        if let Some(phase) = Phase::attempt(event) {
            self.phase(phase);
        }
        if let Some(message) = event["message"].as_str() {
            self.notice(message);
        }
    }
    pub(crate) fn checkpoint_role(&mut self, operator: bool) {
        use crate::terminal::tool_view::Role;
        self.role = Some(if operator { Role::Operator } else { Role::Supervisor });
    }
    /// The number a call is shown under, with its role in a Checkpoint session.
    pub(super) fn shown_number(&self, id: &str) -> Option<String> {
        let number = *self.numbers.get(id)?;
        Some(crate::terminal::tool_view::call_number(number, self.roles.get(id).copied()))
    }
    pub(super) fn assign_number(&mut self, id: &str) -> String {
        if !self.numbers.contains_key(id) {
            let next = self.numbers.values().copied().max().unwrap_or(0) + 1;
            self.numbers.insert(id.to_owned(), next);
            if let Some(role) = self.role {
                self.roles.insert(id.to_owned(), role);
            }
        }
        self.shown_number(id).unwrap_or_default()
    }
    pub fn record_thinking(&self, text: &str) {
        if let Some(live) = &self.live {
            live.thinking(text, self.role);
        }
    }
    pub fn thinking(&mut self) {
        self.set_activity("Sketching \u{b7} thinking");
    }
    pub fn reported_usage(&mut self, value: &Value) {
        if let Some(live) = &self.live {
            live.usage(value);
        } else {
            self.fallback.reported_usage(value);
        }
    }
    pub fn before_text(&mut self, text: &str) {
        if let Some(live) = &self.live {
            live.text(text);
        } else {
            self.fallback.before_text(text);
        }
    }
    pub fn tool_started(&mut self, id: &str, name: &str, input: &Value) {
        self.tool_started_named(id, name, input, None);
    }
    pub fn bash_execution(&self, id: &str, started_at_ms: Option<i64>) {
        if let Some(live) = &self.live {
            let execution = started_at_ms.map_or(Execution::Finishing, |ms| {
                let lag = chrono::Utc::now()
                    .timestamp_millis()
                    .saturating_sub(ms)
                    .max(0);
                let now = Instant::now();
                Execution::Running(
                    now.checked_sub(Duration::from_millis(lag as u64))
                        .unwrap_or(now),
                )
            });
            let _ = live
                .updates
                .send(Update::BashExecution(id.into(), execution));
        }
    }
    pub fn tool_started_named(&mut self, id: &str, name: &str, input: &Value, title: Option<&str>) {
        if let Some(title) = title { self.tool_titles.insert(id.into(), title.into()); }
        // Keep the start input for the whole turn. A later mirror/legacy event
        // with no input must not erase it, while a richer repeated start may
        // replace an empty one.
        let richer = input.as_object().is_none_or(|fields| !fields.is_empty());
        if richer || !self.started_inputs.contains_key(id) {
            self.started_inputs.insert(id.to_owned(), input.clone());
        }
        let number = if self.live.is_some() {
            self.assign_number(id)
        } else {
            String::new()
        };
        if let Some(live) = &self.live {
            if !self.finished.contains_key(id) {
                if let Some(mut lines) =
                    crate::terminal::tool_view::compact::expanded_shell_header(name, input, false)
                {
                    change_view::mark_running(&mut lines[0]);
                    let _ = live.updates.send(Update::ShellCommand(
                        id.to_owned(),
                        crate::terminal::tool_view::numbered(lines, Some(&number)),
                    ));
                }
            }
            if self.tools.contains_key(id) || self.finished.contains_key(id) {
                return;
            }
            self.tools
                .insert(id.to_owned(), (Instant::now(), name.to_owned()));
            let shell = matches!(name, "Bash" | "PowerShell" | "Python" | "Node")
                || (name == "SSH" && input["command"].is_string()
                    && matches!(input["action"].as_str(), None | Some("run"))
                    && input["run_in_background"] != true);
            if crate::terminal::tool_view::lsp::matches(name) {
                let shown = crate::terminal::tool_view::lsp::safe_input(input);
                live.detail(id, name, &format!("Input:\n{shown:#}"));
            } else if crate::terminal::presentation::current().compact && !shell {
                let _ = live.updates.send(Update::Detail(
                    id.into(),
                    name.into(),
                    format!("Input:\n{input:#}"),
                ));
            } else {
                live.detail(id, name, &format!("Input:\n{}", input));
            }
            // The call is printed once, with its result, when it finishes; the
            // status line names what is running meanwhile.
            let label = crate::terminal::tool_view::display_label(name, input, self.workspace.as_deref(), title);
            let header = change_view::running_tool_call(&label, Some(&number));
            live.tool_started(id, header, shell);
            let activity = crate::terminal::tool_view::task_output_activity(name, input)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Running {label}"));
            live.activity(&activity);
        } else {
            self.fallback.tool_started_named(id, name, input, title);
        }
    }
    pub fn tool_finished(
        &mut self,
        id: &str,
        name: &str,
        input: &Value,
        output: &str,
        failed: bool,
    ) {
        self.tool_finished_with_duration(id, name, input, output, failed, None);
    }

    pub fn tool_finished_with_duration(
        &mut self,
        id: &str,
        name: &str,
        input: &Value,
        output: &str,
        failed: bool,
        body_duration: Option<Duration>,
    ) {
        // A mirrored/legacy completion may omit the input; use the start input
        // for deduplication and the final label so it never prints twice or bare.
        let effective_input = if input.as_object().is_none_or(|fields| fields.is_empty()) {
            self.started_inputs.get(id).cloned().unwrap_or_else(|| input.clone())
        } else {
            input.clone()
        };
        let digest = crate::terminal::progress::output_digest(output);
        if self.finished.get(id).is_some_and(|previous| {
            previous.0 == name
                && previous.1 == effective_input
                && previous.2 == digest
                && previous.3 == failed
        }) {
            return;
        }
        self.finished.insert(
            id.to_owned(),
            (name.into(), effective_input.clone(), digest, failed),
        );
        let number = self.assign_number(id);
        if !failed {
            if let Ok(value) = serde_json::from_str::<Value>(output) {
                let change = &value["file_change"];
                // The summary lists the user's files, not the assistant's memory.
                let path = change["path"].as_str();
                if let Some(path) = path.filter(|_| change_view::memory_change(&value).is_none()) {
                    let entry = self.changes.entry(path.to_owned()).or_default();
                    entry.0 += change["added"].as_u64().unwrap_or(0);
                    entry.1 += change["removed"].as_u64().unwrap_or(0);
                    let details = self.change_details.entry(path.to_owned()).or_default();
                    if !details.is_empty() { details.push(change_view::muted("--- Next edit ---")); }
                    if let Some(lines) = change_view::change_in_workspace(output, false, self.workspace.as_deref()) {
                        details.extend(lines.into_iter().skip(1));
                    } else {
                        details.push(change_view::muted("Diff unavailable for this change."));
                    }
                }
            }
        }
        if let Some(live) = &self.live {
            if let Some(todos) = crate::terminal::todos::from_tool(name, &effective_input, output, failed) {
                let _ = live.updates.send(Update::Todos(todos));
            }
            let previous = self.tools.remove(id);
            let elapsed = body_duration.or_else(|| {
                previous
                    .filter(|_| output != deepseek_code_core::db::message_repo::UNFINISHED_TOOL_RESULT)
                    .map(|(start, _)| start.elapsed())
            });
            if crate::terminal::presentation::current().compact || name == "SendMessage" {
                self.compact_finished(live, id, name, &effective_input, output, failed, elapsed);
            } else {
                self.default_finished(live, id, name, &effective_input, output, failed, elapsed);
            }
            let _ = live.updates.send(Update::Copy(
                number,
                crate::terminal::tool_view::copy_command(name, &effective_input),
                crate::terminal::tool_view::named_result_text(name, output),
            ));
            live.activity("Working");
        } else {
            self.fallback
                .tool_finished_with_duration(id, name, &effective_input, output, failed, body_duration);
        }
    }
    pub(crate) fn has_pending_calls(&self) -> bool {
        !self.tools.is_empty()
    }

    /// The executor has stopped and drained its events. Reconcile only calls
    /// still pending in this view, including results saved during cancellation.
    pub(crate) fn finish_interrupted_calls(&mut self) {
        if !self.has_pending_calls() {
            return;
        }
        let mut pending: Vec<_> = self.tools.keys().cloned().collect();
        pending.sort_by_key(|id| self.numbers[id]);
        for id in pending {
            if let Some(viewer) = &self.viewer {
                match viewer.read(|history| history.finished_occurrence(&id)) {
                    Ok(Some(row)) => {
                        let input = row
                            .input
                            .as_deref()
                            .and_then(|json| serde_json::from_str(json).ok())
                            .unwrap_or_default();
                        if let Some(output) = row.output {
                            self.tool_finished(&id, &row.name, &input, &output, row.is_error);
                            continue;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => self.notice(&format!("Could not read the tool outcome: {error}")),
                }
            }
            let name = self.tools[&id].1.clone();
            self.tool_finished(
                &id,
                &name,
                &Value::Null,
                deepseek_code_core::db::message_repo::UNFINISHED_TOOL_RESULT,
                true,
            );
        }
    }

    pub(super) fn default_finished(
        &self,
        live: &LiveTurn,
        id: &str,
        name: &str,
        effective_input: &Value,
        output: &str,
        failed: bool,
        elapsed: Option<Duration>,
    ) {
        let body = crate::terminal::tool_view::detail_body(name, effective_input, output);
        live.detail(
            id,
            &format!("{name} - {}", if failed { "error" } else { "completed" }),
            &body,
        );
        let change = matches!(name, "Write" | "Edit" | "MultiEdit" | "ApplyPatch")
            .then(|| change_view::change(output, failed))
            .flatten();
        if let Some(lines) = change {
            live.detail(
                id,
                &format!("{name} - completed"),
                &format!("{}\n\n{}", change_view::plain(&lines), body),
            );
            let display_lines = crate::terminal::tool_view::numbered(
                change_view::change_in_workspace(output, failed, self.workspace.as_deref())
                    .unwrap_or_else(|| lines.clone()),
                self.shown_number(id),
            );
            // Summary plus four diff rows; a click, where the terminal reports one,
            // shows the diff. Ctrl+O has the full text regardless.
            if display_lines.len() > 1 {
                let (short, full) = crate::terminal::tool_view::change_block(display_lines, elapsed);
                live.finished(id, name, failed, short, Some(full));
            } else {
                let display_lines = crate::terminal::tool_view::with_elapsed(display_lines, elapsed);
                live.finished(id, name, failed, display_lines, None);
            }
        } else {
            let label_input = effective_input;
            let number = self.shown_number(id);
            let title = self.tool_titles.get(id).map(String::as_str);
            let short = crate::terminal::tool_view::numbered(
                crate::terminal::tool_view::titled(
                    crate::terminal::tool_view::finished(
                        name,
                        label_input,
                        output,
                        failed,
                        elapsed,
                        self.workspace.as_deref(),
                    ),
                    name,
                    title,
                    failed,
                ),
                number.as_deref(),
            );
            if name != "TodoWrite" {
                let full = crate::terminal::tool_view::numbered(
                    crate::terminal::tool_view::titled(
                        crate::terminal::tool_view::expanded_block(
                            name,
                            label_input,
                            output,
                            failed,
                            elapsed,
                            self.workspace.as_deref(),
                        ),
                        name,
                        title,
                        failed,
                    ),
                    number.as_deref(),
                );
                if let Some(task) = crate::terminal::tool_view::shell_receipt(name, output, failed) {
                    let _ = live.updates.send(Update::BackgroundFinished(
                        id.into(),
                        name.into(),
                        failed,
                        short,
                        full,
                        task,
                    ));
                } else {
                    let compact = crate::terminal::tool_view::compact_label(name, label_input);
                    live.finished(id, &compact, failed, short, Some(full));
                }
            } else {
                live.finished(id, name, failed, short, None);
            }
        }
        if name == "ExitPlanMode" && !failed {
            if let Ok(value) = serde_json::from_str::<Value>(output) {
                if let Some(plan) = value["plan"].as_str().filter(|_| value["approved"] == true) {
                    live.notice(&format!("Approved plan:\n\n{plan}"));
                }
            }
        }
    }
    pub(super) fn compact_finished(
        &self,
        live: &LiveTurn,
        id: &str,
        name: &str,
        effective_input: &Value,
        output: &str,
        failed: bool,
        elapsed: Option<Duration>,
    ) {
        use crate::terminal::tool_view;
        let mut body = crate::terminal::tool_view::detail_body(name, effective_input, output);
        if let Some(diff) = change_view::details(name, output, failed) {
            body = format!("{diff}\n\n{body}");
        }
        live.detail(
            id,
            &format!("{name} - {}", if failed { "error" } else { "completed" }),
            &body,
        );
        let display = tool_view::display_receipt(name, output, self.viewer.as_ref());
        let title = self.tool_titles.get(id).map(String::as_str);
        let number = self.shown_number(id);
        let numbered =
            |lines| tool_view::numbered(tool_view::titled(lines, name, title, failed), number.as_deref());
        let workspace = self.workspace.as_deref();
        let short = numbered(tool_view::finished(
            name,
            effective_input,
            &display,
            failed,
            elapsed,
            workspace,
        ));
        let full = numbered(tool_view::expanded_block(
            name,
            effective_input,
            &display,
            failed,
            elapsed,
            workspace,
        ));
        if let Some(task) = tool_view::shell_receipt(name, output, failed) {
            let _ = live.updates.send(Update::BackgroundFinished(
                id.into(),
                name.into(),
                failed,
                short,
                full,
                task,
            ));
        } else {
            live.finished(
                id,
                &tool_view::compact_label(name, effective_input),
                failed,
                short,
                Some(full),
            );
        }
    }
    /// Lines written into the transcript as they are, such as a rejected plan.
    pub fn styled_lines(&mut self, lines: Vec<change_view::Line>) {
        match &self.live {
            Some(live) => live.styled(lines),
            None => self.notice(&change_view::plain(&lines)),
        }
    }
    /// Seed this turn's checklist before its first tool call.
    pub fn set_todos(&mut self, todos: Vec<(String, String)>) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::Todos(todos));
        }
    }
    /// Background agents still running when the turn ends.
    pub fn set_running_agents(&mut self, count: usize) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::Agents(count));
        }
    }
    /// Background shells still running, named in the closing line.
    pub fn set_running_shells(&mut self, count: usize) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::Shells(count));
        }
    }
    /// The conversation before this turn, for Ctrl+O.
    pub fn set_pinned_prompt(&self, text: &str) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::PinnedPrompt(text.into()));
        }
    }
    pub fn set_transcript(&mut self, lines: Vec<change_view::Line>) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::Transcript(lines));
        }
    }
    /// Messages sent during the turn and not yet read by the model.
    pub fn queued(&mut self, pending: Vec<String>) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::Queued(pending));
        }
    }
    pub fn queued_delivered(&mut self, text: &str) {
        match &self.live {
            Some(live) => {
                let _ = live.updates.send(Update::QueuedDelivered(text.into()));
            }
            None => self.notice(
                &crate::background_commands::notification_text(text)
                    .unwrap_or_else(|| format!("{} {text}", crate::terminal::prompt_glyph())),
            ),
        }
    }
    pub fn set_draft(&mut self, text: &str) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::SetDraft(text.into()));
        }
    }
    pub fn agent_progress(&mut self, address: Option<crate::background_commands::HistoryAddress>, id: &str, kind: &str, status: &str, tool: Option<&str>) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::AgentProgress(address, id.into(), kind.into(), status.into()));
        } else {
            self.fallback.agent_progress(id, kind, status, tool);
        }
    }
    pub fn tick(&mut self) {
        if self.live.is_none() {
            self.fallback.tick();
        }
    }
    pub fn clear(&mut self) {
        if self.live.is_none() {
            self.fallback.clear();
        }
    }
    pub fn inspection(&mut self, command: &str, text: &str) {
        if let Some(live) = &self.live {
            let _ = live
                .updates
                .send(Update::Inspection(command.into(), text.into()));
        } else {
            self.notice(text);
        }
    }
    pub(crate) fn compaction_notice(&mut self, text: &str) {
        if crate::compaction::is_threshold_start(text) {
            self.deferred_background.get_or_insert_with(Vec::new);
            self.notice(&format!("● {text}"));
        } else if text.starts_with("Model handoff completed") {
            self.notice(&format!("● {text}"));
        } else {
            self.notice(text);
        }
    }

    pub(crate) fn background_notice(&mut self, text: String) {
        if let Some(pending) = &mut self.deferred_background {
            pending.push(text);
        } else {
            self.notice(&text);
        }
    }

    pub(crate) fn flush_background_notices(&mut self) {
        if let Some(pending) = self.deferred_background.take() {
            for notice in pending {
                self.notice(&notice);
            }
        }
    }

    pub fn notice(&mut self, text: &str) {
        #[cfg(test)]
        self.notices.push(text.to_owned());
        if let Some(live) = &self.live {
            live.notice(text);
        } else {
            self.fallback.clear();
            eprintln!("{text}");
        }
    }
    pub(crate) fn mcp_menu_update(&mut self, update: crate::mcp_menu::McpMenuUpdate) {
        if let Some(live) = &self.live {
            live.mcp_menu_update(update);
        } else if let Some(message) = update.error.or(update.notice) {
            self.notice(&message);
        }
    }
    #[cfg(test)]
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }
    pub async fn action(&mut self) -> Option<Action> {
        match &mut self.live {
            Some(live) => live.actions.recv().await,
            None => std::future::pending().await,
        }
    }
    /// `● Changed 2 files (+13 −3)` with one line per file.
    pub(super) fn change_summary(&self) -> Vec<change_view::Line> {
        if self.changes.is_empty() {
            return Vec::new();
        }
        let counts = |(added, removed): (u64, u64)| match (added, removed) {
            (added, 0) => format!("+{added}"),
            (0, removed) => format!("\u{2212}{removed}"),
            (added, removed) => format!("+{added} \u{2212}{removed}"),
        };
        let total = self.changes.values().fold((0, 0), |sum, (a, r)| (sum.0 + a, sum.1 + r));
        let files = self.changes.len();
        let mut lines = vec![change_view::tool_call(
            &format!("Changed {files} file{} ({})", if files == 1 { "" } else { "s" }, counts(total)),
            "Click a file to review · Ctrl+O shows the diffs",
            false,
        )];
        let labels: Vec<String> = self
            .changes
            .keys()
            .map(|path| crate::terminal::display_path::label(path, self.workspace.as_deref()))
            .collect();
        let width = labels.iter().map(|label| label.chars().count()).max().unwrap_or(0);
        for (label, change) in labels.iter().zip(self.changes.values()) {
            lines.push(change_view::muted(&format!("    {label:<width$}  {}", counts(*change))));
        }
        lines
    }
    pub(crate) fn detach_pending(&mut self) {
        if let Some(live) = &self.live {
            let _ = live.updates.send(Update::DetachPending);
        }
    }

    pub fn finish(&mut self, error: Option<&str>) -> Vec<Action> {
        self.flush_background_notices();
        self.running_title.take();
        // Consult the queued request, not a tool's proposed arguments. Only the REPL consumes it.
        let restart_continue = error.is_none()
            && self.finished.values().any(|(name, _, _, failed)| name == "Restart" && !failed)
            && self.viewer.as_ref().is_some_and(|owner| {
                matches!(
                    owner.repository().preference(deepseek_code_core::db::session_store::settings::RESTART_REQUEST),
                    Ok(Some(deepseek_code_core::services::restart_requests::Request::Continue { .. }))
                )
            });
        if let Some(live) = self.live.take() {
            let summary = self.change_summary();
            if !summary.is_empty() {
                let files = self.changes.keys().zip(summary.iter().skip(1)).map(|(path, summary)| crate::terminal::file_review::File {
                    label: crate::terminal::display_path::label(path, self.workspace.as_deref()),
                    summary: summary.clone(),
                    details: self.change_details.get(path).cloned().unwrap_or_default(),
                }).collect();
                let _ = live.updates.send(Update::FileSummary(summary, files));
            }
            live.finish(error, restart_continue)
        } else {
            if restart_continue {
                self.fallback.clear();
            } else {
                self.fallback.finish(error);
            }
            Vec::new()
        }
    }
}
