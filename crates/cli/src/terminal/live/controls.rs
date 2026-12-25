use super::*;

pub(crate) type CancelAtInput = Box<dyn Fn(&'static str) + Send>;

/// The observer can open a prompt without owning the terminal or its join handle.
#[derive(Clone)]
pub struct LiveControls {
    pub(super) updates: mpsc::Sender<Update>,
}

pub struct LiveTurn {
    pub(crate) controls: LiveControls,
    pub actions: async_mpsc::UnboundedReceiver<Action>,
    pub(super) worker: Option<thread::JoinHandle<()>>,
}
impl std::ops::Deref for LiveTurn {
    type Target = LiveControls;

    fn deref(&self) -> &LiveControls {
        &self.controls
    }
}

impl LiveControls {
    pub fn goal_proposal(&self, proposal: Option<(String, String)>) {
        let _ = self.updates.send(Update::GoalProposal(proposal));
    }
}

impl LiveTurn {
    pub fn start(
        mode: &str,
        bindings: crate::keybindings::Keybindings,
        history: Vec<String>,
        tip: Option<String>,
    ) -> Option<Self> {
        Self::start_with_initial(mode, bindings, history, tip, None, None, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_with_initial(
        mode: &str,
        bindings: crate::keybindings::Keybindings,
        history: Vec<String>,
        tip: Option<String>,
        model_label: Option<String>,
        initial_status_bar: Option<crate::terminal::status_bar::StatusBarData>,
        pinned_prompt: Option<String>,
        on_cancel: Option<CancelAtInput>,
    ) -> Option<Self> {
        if crate::terminal::screen_reader()
            || !io::stdin().is_terminal()
            || !io::stdout().is_terminal()
            || !io::stderr().is_terminal()
            || std::env::var("TERM").as_deref() == Ok("dumb")
        {
            return None;
        }
        *crate::terminal::TURN_COMPLETION.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // Take over any input box the idle prompt left on the bottom rows so
        // the first live frame paints in place without erasing the box first.
        let handoff = crate::terminal::take_handoff();
        let (updates, receiver) = mpsc::channel();
        let (actions, action_receiver) = async_mpsc::unbounded_channel();
        let (ready, initialized) = mpsc::sync_channel(1);
        let mode = mode.to_owned();
        let worker = thread::spawn(move || {
            if terminal::enable_raw_mode().is_err() {
                let _ = ready.send(false);
                return;
            }
            let _guard = RawGuard;
            // Arm cleanup before either enable can partially succeed.
            if execute!(
                crate::terminal_output::stderr(),
                EnableBracketedPaste,
                EnableMouseCapture
            )
            .is_err()
            {
                let _ = ready.send(false);
                return;
            }
            let _ = ready.send(true);
            let mut state = State::new(mode);
            state.bindings = bindings;
            state.history = history;
            state.history_index = state.history.len();
            state.tip = tip;
            if let Some(label) = model_label {
                state.model_label = label;
            }
            if let Some(bar) = initial_status_bar {
                state.status_bar = Some(bar);
            }
            let scrollback = crate::terminal::scrollback::Scrollback::take();
            // The welcome banner is outside conversation history. On the first
            // turn, keep it in place instead of shifting the whole screen down.
            let aligned = scrollback.has_welcome();
            let pinned_text = pinned_prompt
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| scrollback.latest_prompt().to_owned());
            let pinned = crate::terminal::pinned_prompt::PinnedPrompt {
                text: pinned_text,
                ..Default::default()
            };
            let mut screen = Frame {
                scrollback,
                pinned,
                aligned,
                top: handoff,
                handed_off: handoff.is_some(),
                ..Frame::default()
            };
            // Publish terminal loss before dropping the action and answer senders.
            let result = run(&mut state, &mut screen, &receiver, &actions, on_cancel.as_deref());
            if result.is_err() {
                #[cfg(unix)]
                let lost = crate::signals::check_terminal_hangup();
                #[cfg(not(unix))]
                let lost = false;
                if !lost {
                    if let Some(publish) = &on_cancel {
                        publish("terminal I/O error");
                    }
                }
            }
            let _ = screen.clear();
            // The prompt that follows starts right below these lines.
            std::mem::take(&mut screen.scrollback).save();
        });
        if initialized.recv().ok() != Some(true) {
            let _ = worker.join();
            return None;
        }
        Some(Self {
            controls: LiveControls { updates },
            actions: action_receiver,
            worker: Some(worker),
        })
    }
    pub fn detail(&self, id: &str, title: &str, body: &str) {
        let _ = self.updates.send(Update::Detail(
            id.into(),
            title.into(),
            body.chars().take(65536).collect(),
        ));
    }
    pub(super) fn group(&self, id: &str, kind: Gathering, label: String, step: GroupStep) {
        let _ = self.updates.send(Update::Group(id.into(), kind, label, step));
    }
    pub(super) fn thinking(&self, text: &str, role: Option<crate::terminal::tool_view::Role>) {
        let _ = self.updates.send(Update::Thinking(text.into(), role));
    }
    pub fn text(&self, text: &str) {
        let _ = self.updates.send(Update::Text(text.into()));
    }
    pub fn notice(&self, text: &str) {
        let _ = self.updates.send(Update::Notice(text.into()));
    }
    pub(super) fn styled(&self, lines: Vec<change_view::Line>) {
        let _ = self.updates.send(Update::Styled(lines));
    }
    pub(super) fn tool_started(&self, id: &str, header: change_view::Line, shell: bool) {
        let _ = self.updates.send(Update::ToolStarted(id.into(), header, shell));
    }
    pub(super) fn finished(
        &self,
        id: &str,
        name: &str,
        failed: bool,
        short: Vec<change_view::Line>,
        full: Option<Vec<change_view::Line>>,
    ) {
        let _ = self.updates.send(Update::Finished(
            id.into(),
            name.into(),
            failed,
            short,
            full,
        ));
    }
    pub fn permission_mode(&self, mode: &str) {
        let _ = self.updates.send(Update::PermissionMode(mode.into()));
    }
    pub fn activity(&self, text: &str) {
        let _ = self.updates.send(Update::Activity(text.into()));
    }
    pub fn usage(&self, value: &Value) {
        let _ = self.updates.send(Update::Usage(value.clone()));
    }
    pub fn context_usage(&self, used: u64) {
        let _ = self.updates.send(Update::ContextUsage(used));
    }
}

impl LiveControls {
    pub fn question(&self, text: String) -> oneshot::Receiver<String> {
        let (send, receive) = oneshot::channel();
        let _ = self.updates.send(Update::Question(text, send));
        receive
    }
    /// A numbered menu below a preview; the reply is the chosen number.
    pub fn choice(&self, lines: Vec<change_view::Line>, question: String, options: Vec<String>) -> oneshot::Receiver<String> {
        let (send, receive) = oneshot::channel();
        let _ = self.updates.send(Update::Choice(lines, question, options, None, send));
        receive
    }
    /// An AskUserQuestion menu; the reply is the option number, or `N\ntext`
    /// for a typed answer on the last option.
    pub fn question_choice(&self, question: String, options: Vec<String>, previews: Vec<Vec<change_view::Line>>, multi: bool) -> oneshot::Receiver<String> {
        let (send, receive) = oneshot::channel();
        let _ = self.updates.send(Update::QuestionChoice(question, options, previews, multi, send));
        receive
    }
    /// A plan review menu. Answers: the option number, `N\ntext` with typed
    /// changes, `esc` to reject, or `edit` after ctrl+g.
    pub fn plan_choice(&self, lines: Vec<change_view::Line>, question: String, options: Vec<String>, footer: String) -> oneshot::Receiver<String> {
        let (send, receive) = oneshot::channel();
        let _ = self.updates.send(Update::Choice(lines, question, options, Some(footer), send));
        receive
    }
    pub fn mcp_menu_update(&self, update: crate::mcp_menu::McpMenuUpdate) {
        let _ = self.updates.send(Update::McpMenu(update));
    }
}

impl LiveTurn {
    pub fn finish(mut self, error: Option<&str>, restart_continue: bool) -> Vec<Action> {
        let _ = self.updates.send(Update::Stop {
            error: error.map(str::to_owned),
            restart_continue,
        });
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let mut pending = Vec::new();
        while let Ok(action) = self.actions.try_recv() {
            pending.push(action);
        }
        pending
    }
}
impl Drop for LiveTurn {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = self.updates.send(Update::Stop {
                error: Some("Interrupted".into()),
                restart_continue: false,
            });
            let _ = worker.join();
        }
    }
}
pub(super) struct RawGuard;
impl Drop for RawGuard {
    fn drop(&mut self) {
        let _ = execute!(crate::terminal_output::stderr(), DisableBracketedPaste, DisableMouseCapture);
        crate::terminal::screen_mode::restore_input(false);
    }
}
