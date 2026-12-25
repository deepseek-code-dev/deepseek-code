use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Idle,
    Sending,
    Thinking,
    Executing,
    Cancelled,
}

impl Phase {
    pub(super) fn detail(self) -> Option<&'static str> {
        match self {
            Self::Sending => Some("sending"),
            Self::Thinking => Some("thinking"),
            Self::Executing => Some("executing"),
            Self::Idle | Self::Cancelled => None,
        }
    }

    pub(super) fn attempt(event: &Value) -> Option<Self> {
        match event["outcome"].as_str()? {
            "retry_wait" | "post_content_retry" => Some(Self::Sending),
            "response_received" | "failed" | "stream_failed" => Some(Self::Idle),
            _ => None,
        }
    }
}

pub(super) struct State {
    /// Streamed text that has arrived but is not on screen yet.
    pub(super) pacer: pacer::Pacer,
    pub(super) goal_proposal: Option<(String, String)>,
    pub(super) mode: String,
    /// The model and effort, then the session's working directory, at the
    /// right of the footer.
    pub(super) model_label: String,
    pub(super) status_bar: Option<crate::terminal::status_bar::StatusBarData>,
    pub(super) workspace: std::path::PathBuf,
    pub(super) shell_context: Option<(std::path::PathBuf, String)>,
    pub(super) shell_expanded: bool,
    /// The highlighted `/` command, and whether Esc closed the menu.
    pub(super) menu_selected: usize,
    pub(super) menu_hidden: bool,
    pub(super) activity: String,
    pub(super) phase: Phase,
    pub(super) hook_activity: Option<String>,
    pub(super) context_started: Instant,
    pub(super) draft: Draft,
    pub(super) saved_draft: Option<Draft>,
    /// Text typed during a plain permission prompt; it returns to the input
    /// box when the prompt closes instead of answering it.
    pub(super) typeahead: String,
    /// Text Esc moved out of the buffer so the prompt can be answered; it
    /// follows the draft into the input box.
    pub(super) kept: String,
    pub(super) answer: Option<oneshot::Sender<String>>,
    /// A pending menu question; its reply goes through `answer`.
    pub(super) choice: Option<Choice>,
    pub(super) mcp_menu: Option<crate::mcp_menu::MenuState>,
    pub(super) background_counts: Option<crate::background_commands::BackgroundCounts>,
    pub(super) task_panel: Option<tasks_panel::Panel>,
    pub(super) panel_client: Option<tasks_panel::Client>,
    pub(super) monitors: usize,
    pub(super) crons: usize,
    pub(super) partial: String,
    pub(super) usage: crate::terminal::progress::ReportedUsage,
    /// Characters received since the last reported output count.
    pub(super) generated_characters: usize,
    pub(super) started: Instant,
    pub(super) activity_started: Instant,
    pub(super) bindings: crate::keybindings::Keybindings,
    pub(super) key_pending: crate::keybindings::Pending,
    pub(super) details: crate::terminal::input::editor::DetailsPanel,
    pub(super) detail_entries: Vec<(String, String, String)>,
    pub(super) group: Option<Group>,
    /// Calls that have started and not finished, in the order they started.
    pub(super) running: Vec<Running>,
    pub(super) shell_commands: std::collections::HashMap<String, Vec<change_view::Line>>,
    pub(super) inspected_shell: Option<String>,
    /// Messages typed during the turn, shown until the model reads them.
    pub(super) queued: Vec<String>,
    pub(super) notices: Vec<String>,
    pub(super) copy_feedback: Option<String>,
    pub(super) status_page: Option<String>,
    pub(super) inspection_title: String,
    pub(super) inspection_scroll: usize,
    pub(super) agent_center_command: Option<&'static str>,
    pub(super) agent_detail: Option<crate::background_commands::HistoryAddress>,
    pub(super) transcript: Vec<change_view::Line>,
    pub(super) shells: usize,
    /// When ctrl+x was pressed, for the ctrl+x ctrl+s chord.
    pub(super) chord: Option<Instant>,
    pub(super) todos: Vec<(String, String)>,
    pub(super) todos_collapsed: bool,
    pub(super) todo_preview: crate::terminal::todos::Preview,
    pub(super) agents: usize,
    pub(super) foreground_agents: Vec<(crate::background_commands::HistoryAddress, String)>,
    pub(super) agent_panel: Vec<crate::background_commands::Agent>,
    /// Draft states before each edit, for ctrl+_.
    pub(super) undo: Vec<Draft>,
    /// When reasoning began and last streamed, for "Thought for 2s".
    pub(super) thinking_span: Option<(Instant, Instant)>,
    pub(super) thinking_characters: usize,
    pub(super) thinking_entry: Option<usize>,
    /// The current reasoning, for the live `● Thinking for 2s…` preview.
    pub(super) thinking_preview: String,
    pub(super) thinking_role: Option<crate::terminal::tool_view::Role>,
    pub(super) history: Vec<String>,
    pub(super) history_index: usize,
    pub(super) history_draft: String,
    pub(super) tip: Option<String>,
    pub(super) markdown: crate::terminal::markdown::MarkdownStream,
    /// The next text line starts an answer block and gets the `●` marker.
    pub(super) block_start: bool,
    /// Shown while the model works, as in "Brewing… (12s)".
    pub(super) verb: &'static str,
    pub(super) frame: usize,
}

/// A call in progress, drawn where its result will be written.
pub(super) struct Running {
    pub(super) id: String,
    pub(super) header: change_view::Line,
    pub(super) execution: Execution,
    pub(super) shell: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Execution {
    Queued,
    Running(Instant),
    Finishing,
}

impl Execution {
    pub(super) fn status(self) -> change_view::Line {
        match self {
            Self::Queued => change_view::muted("  ⎿  Queued…"),
            Self::Finishing => change_view::muted("  ⎿  Finishing…"),
            Self::Running(start) => {
                let elapsed = start.elapsed().as_secs();
                let detail = if elapsed >= 2 {
                    format!(" ({})", short_duration(elapsed))
                } else {
                    String::new()
                };
                change_view::running(&detail)
            }
        }
    }
}

/// Rows of reasoning shown under `● Thinking for 2s…` while it streams.
pub(super) const THINKING_PREVIEW_ROWS: usize = 2;

/// Commands `submit` accepts while the model works.
pub(super) const LIVE_COMMANDS: &[&str] = &[
    "/agents",
    "/btw",
    "/copy-session-id",
    "/background",
    "/goal",
    "/mcp",
    "/subagents",
    "/status",
    "/tasks",
];

/// Spinner glyphs, played forward and back.
pub(super) const SPINNER: &[&str] = if cfg!(target_os = "macos") {
    &["\u{b7}", "\u{2722}", "\u{2733}", "\u{2736}", "\u{273b}", "\u{273d}"]
} else {
    &["\u{b7}", "\u{2722}", "*", "\u{2736}", "\u{273b}", "\u{273d}"]
};

pub(super) const VERBS: &[&str] = &[
    "Brewing", "Pondering", "Composing", "Crafting", "Mulling", "Tinkering", "Cogitating", "Assembling",
    "Percolating", "Untangling", "Sketching", "Weaving", "Noodling", "Puzzling", "Forging", "Polishing",
    "Simmering", "Calibrating", "Distilling", "Orchestrating", "Spelunking", "Whittling", "Kneading",
    "Marinating", "Scheming", "Synthesizing", "Wrangling", "Conjuring", "Deliberating", "Fermenting",
];

/// Shown in the closing line, as in "✻ Churned for 7m 7s".
pub(super) const PAST_VERBS: &[&str] = &[
    "Baked", "Brewed", "Churned", "Cogitated", "Cooked", "Crunched", "Mulled", "Pondered",
    "Sautéed", "Simmered", "Worked", "Crafted", "Whittled", "Kneaded", "Distilled",
];

pub(super) fn spinner_glyph(frame: usize) -> &'static str {
    let cycle = SPINNER.len() * 2;
    let position = frame % cycle;
    SPINNER[if position < SPINNER.len() { position } else { cycle - 1 - position }]
}

/// `12s`, `4m 13s` or `1h 2m 3s`.
pub(super) fn short_duration(seconds: u64) -> String {
    crate::terminal::progress::human_duration(Duration::from_secs(seconds))
}

/// `950` or `13.7k`.
pub(super) fn short_count(count: u64) -> String {
    if count < 1000 {
        count.to_string()
    } else if count < 1_000_000 {
        format!("{:.1}k", count as f64 / 1000.0)
    } else {
        format!("{:.1}m", count as f64 / 1_000_000.0)
    }
}

impl State {
    pub(super) fn input_hint(&self) -> String {
        if self.answer.is_some() && self.goal_proposal.is_none() {
            "  ↑ Answer the question above: type your choice or reply, then press Enter.".into()
        } else if self.goal_proposal.is_some() {
            if self.answer.is_some() {
                "  Goal proposal pending; finish the current question first.".into()
            } else {
                "  Proposed goal: Ctrl+Y approve · Ctrl+N decline. Work continues while you decide."
                    .into()
            }
        } else if let Some(tip) = &self.tip {
            format!("  \u{23bf}  Tip: {tip}")
        } else {
            deepseek_code_core::config::ui_language::text(
                "Tab to queue message · Enter to steer message",
                "Tab 排队消息 · Enter 引导当前任务",
            )
            .into()
        }
    }
    pub(super) fn new(mode: String) -> Self {
        Self {
            pacer: Default::default(),
            goal_proposal: None,
            mode,
            model_label: String::new(),
            status_bar: None,
            workspace: Default::default(),
            shell_context: None,
            shell_expanded: false,
            menu_selected: 0,
            menu_hidden: false,
            activity: "Waiting for response".into(),
            phase: Phase::Idle,
            hook_activity: None,
            context_started: Instant::now(),
            draft: Draft::default(),
            saved_draft: None,
            typeahead: String::new(),
            kept: String::new(),
            answer: None,
            choice: None,
            mcp_menu: None,
            background_counts: None,
            task_panel: None,
            panel_client: None,
            monitors: 0,
            crons: 0,
            partial: String::new(),
            usage: Default::default(),
            generated_characters: 0,
            started: Instant::now(),
            activity_started: Instant::now(),
            bindings: Default::default(),
            key_pending: Default::default(),
            details: Default::default(),
            detail_entries: Vec::new(),
            group: None,
            running: Vec::new(),
            shell_commands: Default::default(),
            inspected_shell: None,
            queued: Vec::new(),
            notices: Vec::new(),
            copy_feedback: None,
            status_page: None,
            inspection_title: "Status".into(),
            inspection_scroll: 0,
            agent_center_command: None,
            agent_detail: None,
            transcript: Vec::new(),
            shells: 0,
            chord: None,
            todos: Vec::new(),
            todos_collapsed: false,
            todo_preview: Default::default(),
            agents: 0,
            foreground_agents: Vec::new(),
            agent_panel: Vec::new(),
            undo: Vec::new(),
            thinking_span: None,
            thinking_characters: 0,
            thinking_entry: None,
            thinking_preview: String::new(),
            thinking_role: None,
            history: Vec::new(),
            history_index: 0,
            history_draft: String::new(),
            tip: None,
            markdown: crate::terminal::markdown::MarkdownStream::new(std::env::var_os("NO_COLOR").is_none()),
            block_start: true,
            verb: VERBS[std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |time| time.subsec_nanos() as usize)
                % VERBS.len()],
            frame: 0,
        }
    }
    /// The `/` menu while the model works: only the commands that run
    /// during a turn, as (name, description).
    pub(super) fn menu(&self) -> Vec<(String, String)> {
        if self.menu_hidden || self.answer.is_some() || self.choice.is_some() || self.mcp_menu.is_some() {
            return Vec::new();
        }
        let commands: Vec<(String, String)> = crate::command_catalog::COMMANDS
            .iter()
            .filter(|(name, _)| LIVE_COMMANDS.contains(name))
            .map(|(name, description)| (name.to_string(), description.to_string()))
            .collect();
        let text: String = self.draft.characters.iter().collect();
        crate::terminal::input::editor::matches(&commands, &text).into_iter().map(|index| commands[index].clone()).collect()
    }
    /// Menu keys: arrows move, Tab or Enter fills in the command. True when
    /// the key was one of them.
    pub(super) fn menu_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        let items = self.menu();
        if items.is_empty() || key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return false;
        }
        let selected = self.menu_selected.min(items.len() - 1);
        let text: String = self.draft.characters.iter().collect();
        match key.code {
            KeyCode::Up => self.menu_selected = (selected + items.len() - 1) % items.len(),
            KeyCode::Down => self.menu_selected = (selected + 1) % items.len(),
            KeyCode::PageUp => self.menu_selected = selected.saturating_sub(5),
            KeyCode::PageDown => self.menu_selected = (selected + 5).min(items.len() - 1),
            KeyCode::Esc => self.menu_hidden = true,
            KeyCode::Tab => self.draft.set(&format!("{} ", items[selected].0)),
            KeyCode::Enter if text != items[selected].0 => self.draft.set(&format!("{} ", items[selected].0)),
            _ => return false,
        }
        true
    }
    /// The activity line: `✢ Brewing… (4m 13s · ↑ 24.6k ↓ 13.7k tokens · thinking)`.
    pub(super) fn set_phase(&mut self, phase: Phase) {
        if self.phase == Phase::Cancelled {
            return;
        }
        self.phase = if !self.running.is_empty() && phase != Phase::Cancelled {
            Phase::Executing
        } else {
            phase
        };
    }

    pub(super) fn end_call(&mut self, id: &str) {
        if self.active_command().is_some_and(|call| call.id == id) {
            self.shell_expanded = false;
        }
        let count = self.running.len();
        self.running.retain(|call| call.id != id);
        if self.running.len() != count && self.running.is_empty() {
            self.set_phase(Phase::Sending);
        }
    }

    pub(super) fn bash_execution(&mut self, id: &str, execution: Execution) {
        let previous = self.active_command().map(|c| c.id.clone());
        if let Some(call) = self.running.iter_mut().find(|call| call.id == id) {
            call.execution = execution;
        }
        if previous.as_ref() != self.active_command().map(|c| &c.id) {
            self.shell_expanded = false;
        }
    }

    // Announcements and permission prompts can change the activity label before
    // any process runs. Output and Ctrl+B share the same executing occurrence.
    pub(super) fn active_command(&self) -> Option<&Running> {
        self.running.iter().rev().find(|call| {
            call.shell
                && matches!(call.execution, Execution::Running(_))
                && self.detail_entries.iter().rev().any(|(id, name, _)| {
                    id == &call.id && matches!(name.as_str(), "Bash" | "Node" | "SSH")
                })
        })
    }

    pub(super) fn running_command(&self) -> bool {
        self.active_command().is_some()
    }

    pub(super) fn context_work(&self) -> Option<crate::terminal::progress::compaction::ContextWork<'_>> {
        if self.answer.is_some() || self.goal_proposal.is_some() || self.phase == Phase::Cancelled {
            return None;
        }
        crate::terminal::progress::compaction::ContextWork::parse(self.hook_activity.as_deref()?)
    }

    pub(super) fn status_line(&self) -> String {
        let label = if self.answer.is_some() {
            "Waiting for your answer".to_owned()
        } else if self.phase == Phase::Cancelled {
            "Cancelling".to_owned()
        } else if let Some(hook) = &self.hook_activity {
            hook.clone()
        } else if !self.foreground_agents.is_empty() {
            "Waiting for foreground agent".to_owned()
        } else if self.activity.starts_with("Running Bash")
            || self.running_command()
            || (self.activity.starts_with("Running") && !self.running.is_empty())
        {
            // The call itself shows above, in its transcript form.
            "Working".to_owned()
        } else if self.activity.starts_with("Running") || self.activity == "Cancelling" {
            self.activity.clone()
        } else {
            self.verb.to_owned()
        };
        let mut details = vec![short_duration(self.started.elapsed().as_secs())];
        // Both add up the requests of this turn.
        let input = self.usage.new_input();
        let output = self.usage.total_output() + (self.generated_characters as u64).div_ceil(4);
        let counts: Vec<_> = [("\u{2191}", input), ("\u{2193}", output)]
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .map(|(arrow, count)| format!("{arrow} {}", short_count(count)))
            .collect();
        if !counts.is_empty() {
            details.push(format!("{} tokens", counts.join(" ")));
        }
        if self.answer.is_none() {
            if let Some(detail) = self.phase.detail() {
                details.push(detail.into());
            }
        }
        format!("{} {label}\u{2026} ({})", spinner_glyph(self.frame), details.join(" \u{b7} "))
    }
    pub(super) fn detail(&mut self, id: String, title: String, body: String) {
        if let Some(entry) = self.detail_entries.iter_mut().find(|entry| entry.0 == id) {
            *entry = (id, title, body);
        } else {
            self.detail_entries.push((id, title, body));
        }
        self.details.update_entries(
            self.detail_entries
                .iter()
                .map(|(_, title, body)| (title.clone(), body.clone()))
                .collect(),
        );
    }
    pub(super) fn append_thinking(&mut self, text: &str) {
        let characters = text.chars().count();
        self.generated_characters = self.generated_characters.saturating_add(characters);
        let index = match self.thinking_entry {
            Some(index) => index,
            None => {
                let index = self
                    .detail_entries
                    .iter()
                    .position(|entry| entry.0 == "thinking")
                    .unwrap_or(self.detail_entries.len());
                self.detail("thinking".into(), "Thinking".into(), String::new());
                self.thinking_entry = Some(index);
                index
            }
        };
        let remaining = 65536usize.saturating_sub(self.thinking_characters);
        let end = text
            .char_indices()
            .nth(remaining)
            .map_or(text.len(), |(byte, _)| byte);
        let appended = &text[..end];
        self.thinking_characters += characters.min(remaining);
        self.detail_entries[index].2.push_str(appended);
        self.details.append_body(index, appended);
    }

    pub(super) fn cycle_permission(&self, actions: &async_mpsc::UnboundedSender<Action>) {
        // This is a mode-control event, never a queued prompt or an answer.
        let _ = actions.send(Action::CyclePermission);
    }
    pub(super) fn decide_goal(&mut self, approved: bool, actions: &async_mpsc::UnboundedSender<Action>) {
        if let Some((id, _)) = self.goal_proposal.take() {
            let _ = actions.send(Action::GoalDecision { id, approved });
        }
    }

    pub(super) fn question(&mut self, reply: oneshot::Sender<String>) {
        self.task_panel = None;
        self.dismiss_closed_question();
        self.saved_draft = Some(std::mem::take(&mut self.draft));
        self.answer = Some(reply);
    }
    /// The draft the prompt hid, with anything typed ahead appended at the
    /// end; the kept text comes first, then the buffer. Both are cleared.
    pub(super) fn saved_draft_with_typeahead(&mut self) -> Draft {
        let mut draft = self.saved_draft.take().unwrap_or_default();
        if !self.kept.is_empty() || !self.typeahead.is_empty() {
            draft.cursor = draft.characters.len();
            let kept = std::mem::take(&mut self.kept);
            let typeahead = std::mem::take(&mut self.typeahead);
            draft.insert(&kept);
            draft.insert(&typeahead);
        }
        draft
    }
    /// Puts the hidden draft back after the prompt closes, keeping text
    /// typed during the prompt in the input box.
    pub(super) fn restore_draft(&mut self) {
        self.draft = self.saved_draft_with_typeahead();
    }
    pub(super) fn dismiss_closed_question(&mut self) -> bool {
        if self.answer.as_ref().is_some_and(oneshot::Sender::is_closed) {
            self.answer = None;
            self.choice = None;
            self.restore_draft();
            return true;
        }
        false
    }

    pub(super) fn open_tasks(&mut self) {
        let Some(client) = &self.panel_client else {
            return;
        };
        let mut panel = tasks_panel::Panel::default();
        panel.request(
            client,
            tasks_panel::Request::View(tasks_panel::View::List),
            false,
        );
        self.task_panel = Some(panel);
    }

    pub(super) fn task_panel_key(&mut self, key: crossterm::event::KeyEvent) {
        let panel = self.task_panel.as_mut().unwrap();
        match panel.key(key, crate::terminal::size().0.into()) {
            tasks_panel::Step::Close => self.task_panel = None,
            tasks_panel::Step::Request(request) => {
                panel.request(self.panel_client.as_ref().unwrap(), request, false)
            }
            tasks_panel::Step::Stay => {}
        }
    }

    pub(super) fn poll_task_panel(&mut self) -> Option<String> {
        let panel = self.task_panel.as_mut()?;
        match panel.poll(self.panel_client.as_ref()?)? {
            Ok(response) => {
                let opened = panel.opened();
                if !panel.apply(response) {
                    self.task_panel = None;
                    return (!opened).then(|| "No background tasks.".into());
                }
                None
            }
            Err(error) => {
                self.task_panel = None;
                Some(format!("Tasks: {error:#}"))
            }
        }
    }

    pub(super) fn mcp_menu_key(
        &mut self,
        key: crossterm::event::KeyEvent,
        actions: &async_mpsc::UnboundedSender<Action>,
    ) -> bool {
        if self.choice.is_some() {
            return false;
        }
        let Some(menu) = self.mcp_menu.as_mut() else {
            return false;
        };
        match menu.handle_key(key) {
            crate::mcp_menu::MenuEffect::Close => {
                self.mcp_menu = None;
            }
            crate::mcp_menu::MenuEffect::Request(request) => {
                let _ = actions.send(Action::McpMenu(request));
            }
            crate::mcp_menu::MenuEffect::None => {}
        }
        true
    }
}

impl State {
    /// Makes a sent line available to Up, here and at the prompt after the turn.
    pub(super) fn remember(&mut self, text: &str) {
        crate::terminal::remember_line(text);
        if self.history.last().is_none_or(|last| last != text) {
            self.history.push(text.to_owned());
        }
        self.history_index = self.history.len();
        self.history_draft = String::new();
    }
    pub(super) fn queue_message(&mut self, actions: &async_mpsc::UnboundedSender<Action>) -> bool {
        if self.answer.is_some() || self.draft.characters.iter().all(|ch| ch.is_whitespace()) {
            return false;
        }
        let text = self.draft.take();
        self.undo.clear();
        if crate::vault_panel::is_command(&text) {
            self.notices.push(crate::vault_panel::LOCAL_ONLY.into());
            return false;
        }
        self.remember(&text);
        self.queued.push(text.clone());
        let _ = actions.send(Action::Queue(text));
        true
    }

    /// An exact project alias takes precedence over a partial command menu
    /// match (e.g. /a would otherwise complete to /agents).
    pub(super) fn queue_alias_key(
        &mut self,
        key: KeyEvent,
        text: &str,
        actions: &async_mpsc::UnboundedSender<Action>,
    ) -> bool {
        use deepseek_code_core::skills::aliases;
        if !matches!(key.code, KeyCode::Enter | KeyCode::Tab)
            || !key.modifiers.is_empty()
            || self.answer.is_some()
        {
            return false;
        }
        if key.code == KeyCode::Enter
            && text.ends_with('\\')
            && self.draft.cursor == self.draft.characters.len()
        {
            return false;
        }
        let (Some(name), Some((data, _))) = (aliases::invoked_name(text), &self.shell_context)
        else {
            return false;
        };
        aliases::load(data, &self.workspace)
            .is_ok_and(|aliases| aliases.entries.iter().any(|a| a.name == name))
            && self.queue_message(actions)
    }

    pub(super) fn submit(&mut self, actions: &async_mpsc::UnboundedSender<Action>) -> Option<String> {
        let text = self.draft.take();
        self.undo.clear();
        if crate::vault_panel::is_command(&text) {
            return Some(crate::vault_panel::LOCAL_ONLY.into());
        }
        if self.answer.is_none() {
            // A stashed draft comes back at the next prompt.
            let mut stash = crate::terminal::stash();
            stash.1 = stash.0.is_some();
        }
        if let Some(answer) = self.answer.take() {
            let _ = answer.send(text);
            self.restore_draft();
            return None;
        }
        if text.trim().is_empty() {
            return None;
        }
        self.remember(&text);
        if let Some(question) = text.trim().strip_prefix("/btw ") {
            if question.trim().is_empty() {
                return Some("Usage: /btw QUESTION".into());
            }
            let _ = actions.send(Action::SideQuestion(question.trim().into()));
            return Some("Side question submitted; main task continues.".into());
        }
        if text.trim() == "/tasks" && self.background_counts.is_some() {
            self.open_tasks();
            return None;
        }
        if matches!(text.trim(), "/agents" | "/subagents") {
            self.agent_center_command = Some(if text.trim() == "/subagents" { "/subagents" } else { "/agents" });
            return None;
        }
        if text.trim() == "/mcp" {
            self.mcp_menu = Some(crate::mcp_menu::MenuState::new_loading());
            let _ = actions.send(Action::McpMenu(crate::mcp_menu::McpMenuRequest::Refresh));
            return None;
        }
        if crate::mcp_menu::is_live_mcp_command(&text) {
            let _ = actions.send(Action::Submit(text));
            return None;
        }
        if text.split_whitespace().next() == Some("/mcp") {
            return Some("This /mcp command was not queued; try again after this turn. While working, use /mcp or /mcp list|state|enable|disable|reconnect.".into());
        }
        if text.trim() == "/background" {
            let _ = actions.send(Action::Detach);
            return Some("Detaching from the active worker; its request continues.".into());
        }
        let (command, argument) = text.trim().split_once(char::is_whitespace).unwrap_or((text.trim(), ""));
        if command == "/goal" && (argument.trim().is_empty() || crate::session_commands::is_goal_clear(argument)) {
            let _ = actions.send(Action::Submit(text));
            return None;
        }
        // Status reads state only, so it answers now instead of after the turn.
        if crate::session_commands::is_live_inspection(&text) {
            let _ = actions.send(Action::Submit(text));
            return None;
        }
        if text.trim().starts_with('/') && !(self.goal_proposal.is_some() && self.activity.starts_with("Task complete")) {
            return Some("While working, use /btw QUESTION, /mcp, /status, /tasks, /tasks show ID or type a prompt to queue; other commands are available after completion.".into());
        }
        // Plain text waits under the work until the model reads it; the turn's
        // owner says when anything else runs.
        let _ = actions.send(Action::Submit(text));
        None
    }
}
/// The prompt's editing shortcuts in the input during a turn, as in the
/// reference CLI: Ctrl+A/E, Ctrl+U/K and Ctrl+Y, ctrl+_ undo, `\` + Enter,
/// ctrl+g and ctrl+s. True when the key was one of them.
pub(super) fn edit_draft(state: &mut State, screen: &mut Frame, key: crossterm::event::KeyEvent) -> io::Result<bool> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let before = state.draft.clone();
    match key.code {
        KeyCode::Char('a') if control => state.draft.cursor = 0,
        KeyCode::Char('e') if control => state.draft.cursor = state.draft.characters.len(),
        KeyCode::Char('u') if control => {
            let cut = state.draft.cut(0..state.draft.cursor);
            state.draft.cursor = 0;
            if !cut.is_empty() {
                *crate::terminal::killed() = cut;
            }
        }
        KeyCode::Char('k') if control => {
            let cut = state
                .draft
                .cut(state.draft.cursor..state.draft.characters.len());
            if !cut.is_empty() {
                *crate::terminal::killed() = cut;
            }
        }
        KeyCode::Char('y') if control => {
            let killed = crate::terminal::killed().clone();
            state.draft.insert(&killed);
        }
        KeyCode::Char('\x1f') | KeyCode::Char('_' | '7' | '/' | '-') if control || key.code == KeyCode::Char('\x1f') => {
            if let Some(previous) = state.undo.pop() {
                state.draft = previous;
            }
            return Ok(true);
        }
        KeyCode::Char('s') if control => {
            let mut stash = crate::terminal::stash();
            if state.draft.characters.is_empty() {
                if let Some(text) = stash.0.take() {
                    state.draft.set(&text);
                }
            } else {
                *stash = (Some(state.draft.take()), false);
            }
        }
        KeyCode::Char('g') if control => {
            screen.clear()?;
            let edited = crate::terminal::input::editor::edit_externally(&state.draft.characters.iter().collect::<String>())?;
            state.draft.set(&edited);
            screen.size = (0, 0);
        }
        KeyCode::Enter
            if key.modifiers.is_empty()
                && state.draft.cursor == state.draft.characters.len()
                && state.draft.characters.last() == Some(&'\\') =>
        {
            state.draft.cut(state.draft.cursor - 1..state.draft.cursor);
            state.draft.cursor = state.draft.characters.len();
            state.draft.insert("\n");
        }
        _ => return Ok(false),
    }
    if state.draft.characters != before.characters {
        state.undo.push(before);
    }
    Ok(true)
}
