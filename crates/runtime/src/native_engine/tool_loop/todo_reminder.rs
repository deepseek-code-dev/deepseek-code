//! Reminders about an unfinished or stale todo list.
use super::*;

const STALE_TODO_TURN_THRESHOLD: usize = 12;

/// The reminder comes again after as many requests as the first time.
const STALE_TODO_COOLDOWN_TURNS: usize = STALE_TODO_TURN_THRESHOLD - 1;

const MAX_REMINDER_TODO_ITEMS: usize = 8;

#[derive(Debug, Default)]
pub(super) struct TodoReminderState {
    turns_since_update: usize,
    pub(super) cooldown: usize,
}

impl TodoReminderState {
    pub(super) fn reset(&mut self) {
        self.turns_since_update = 0;
        self.cooldown = 0;
    }

    /// Continues the count of earlier turns, so short turns reach it as well.
    fn resume(&mut self, trail: &TodoTrail) {
        self.turns_since_update = trail.since_update.unwrap_or(trail.steps);
        self.cooldown = trail
            .since_reminder
            .map_or(0, |steps| STALE_TODO_COOLDOWN_TURNS.saturating_sub(steps));
    }

    fn record_turn(&mut self, updated_todo: bool) -> Option<usize> {
        if updated_todo {
            self.reset();
            return None;
        }
        self.turns_since_update = self.turns_since_update.saturating_add(1);
        if self.cooldown > 0 {
            self.cooldown -= 1;
            return None;
        }
        if self.turns_since_update >= STALE_TODO_TURN_THRESHOLD {
            self.cooldown = STALE_TODO_COOLDOWN_TURNS;
            return Some(self.turns_since_update);
        }
        None
    }
}

const STALE_HEADER: &str = "The session todo list still has ";
const ACTIVE_HEADER: &str = "Active session todo list (";

/// What the visible history says of the todo list, in tool steps.
#[derive(Debug, Default, PartialEq)]
pub(super) struct TodoTrail {
    steps: usize,
    since_update: Option<usize>,
    /// Only a reminder sent after the last update counts.
    since_reminder: Option<usize>,
}

impl TodoTrail {
    fn step(&mut self, updated: bool) {
        self.steps += 1;
        for since in [&mut self.since_update, &mut self.since_reminder].into_iter().flatten() {
            *since += 1;
        }
        if updated {
            (self.since_update, self.since_reminder) = (Some(0), None);
        }
    }

    fn text(&mut self, text: &str) {
        if text.contains(STALE_HEADER) || text.contains(ACTIVE_HEADER) {
            self.since_reminder = Some(0);
        }
    }

    pub(super) fn of_anthropic(messages: &[AnthropicMessage]) -> Self {
        let mut trail = Self::default();
        for message in messages {
            match &message.content {
                AnthropicContent::Text(text) if message.role == "user" => trail.text(text),
                AnthropicContent::Text(_) => {}
                AnthropicContent::Blocks(blocks) if message.role == "user" => {
                    for block in blocks {
                        if let ContentBlock::Text { text } = block {
                            trail.text(text);
                        }
                    }
                }
                AnthropicContent::Blocks(blocks) => {
                    let calls = blocks.iter().filter_map(|block| match block {
                        ContentBlock::ToolUse { name, input, .. } => Some(is_todo_write_call(name, input)),
                        _ => None,
                    });
                    if let Some(updated) = calls.reduce(|a, b| a || b) {
                        trail.step(updated);
                    }
                }
            }
        }
        trail
    }

    pub(super) fn of_openai(messages: &[OpenAIMessage]) -> Self {
        let mut trail = Self::default();
        for message in messages {
            if message.role == "user" {
                match &message.content {
                    OpenAIContent::Text(text) => trail.text(text),
                    OpenAIContent::Multi(parts) => {
                        for part in parts {
                            if let crate::native_engine::openai_client::OpenAIContentPart::Text { text } = part {
                                trail.text(text);
                            }
                        }
                    }
                }
            }
            let calls = message.tool_calls.iter().flatten().map(|call| {
                let input = serde_json::from_str(&call.function.arguments).unwrap_or(Value::Null);
                is_todo_write_call(&call.function.name, &input)
            });
            if let Some(updated) = calls.reduce(|a, b| a || b) {
                trail.step(updated);
            }
        }
        trail
    }
}

fn format_stale_todo_reminder(
    todos: &[crate::tools::tasks::TodoItem],
    turns_since_update: Option<usize>,
) -> Option<String> {
    let incomplete: Vec<_> = todos
        .iter()
        .filter(|item| item.status != "completed")
        .collect();
    if incomplete.is_empty() {
        return None;
    }
    let total = todos.len();
    let completed = total.saturating_sub(incomplete.len());
    let mut lines = Vec::new();
    for item in incomplete.iter().take(MAX_REMINDER_TODO_ITEMS) {
        let preview: String = item
            .content
            .chars()
            .filter(|ch| !ch.is_control())
            .take(160)
            .collect();
        lines.push(format!("- [{}] {}", item.status, preview.trim()));
    }
    if incomplete.len() > MAX_REMINDER_TODO_ITEMS {
        lines.push(format!(
            "- ... and {} more incomplete item(s)",
            incomplete.len() - MAX_REMINDER_TODO_ITEMS
        ));
    }
    let body = lines.join("\n");
    let header = match turns_since_update {
        Some(turns) => format!(
            "{STALE_HEADER}{} incomplete item(s) ({completed}/{total} completed) and has not been updated for {turns} tool turn(s):",
            incomplete.len()
        ),
        None => format!(
            "{ACTIVE_HEADER}{completed}/{total} completed, {} remaining):",
            incomplete.len()
        ),
    };
    let instruction = match turns_since_update {
        Some(_) => "If you have started, completed, or changed any of these steps, call `TodoWrite` (or `dc-todo-write` inside Bash) now to keep the todo list synchronized with actual progress.",
        None => "Keep this list synchronized via `TodoWrite` (or `dc-todo-write` inside Bash) as you start (`in_progress`) and verify (`completed`) each step.",
    };
    Some(format!(
        "<system-reminder>\n{header}\n{body}\n\n{instruction}\n</system-reminder>"
    ))
}

pub(super) fn append_anthropic_user_reminder(messages: &mut Vec<AnthropicMessage>, reminder: String) {
    if let Some(last) = messages.last_mut() {
        if last.role == "user" {
            match &mut last.content {
                AnthropicContent::Text(text) => {
                    let existing = std::mem::take(text);
                    last.content = AnthropicContent::Blocks(vec![
                        ContentBlock::Text { text: existing },
                        ContentBlock::Text { text: reminder },
                    ]);
                }
                AnthropicContent::Blocks(blocks) => {
                    blocks.push(ContentBlock::Text { text: reminder });
                }
            }
            return;
        }
    }
    messages.push(AnthropicMessage {
        role: "user".into(),
        // The cache breakpoint turns trailing strings into blocks. Keep that
        // shape after the breakpoint moves to the next request's last row.
        content: AnthropicContent::Blocks(vec![ContentBlock::Text { text: reminder }]),
    });
}

/// Whether a tool call replaces the todo list: `TodoWrite` itself, or a `Bash`
/// command that runs the `dc-todo-write` brush builtin.
pub(super) fn is_todo_write_call(name: &str, input: &Value) -> bool {
    name == "TodoWrite"
        || (name == "Bash"
            && input["command"]
                .as_str()
                .is_some_and(|command| command.contains(crate::tools::brush_todo::WRITE_COMMAND)))
}

impl ToolLoopExecutor {
    async fn read_session_todos(&self) -> Vec<crate::tools::tasks::TodoItem> {
        let Some(root) = self
            .search_config_path
            .as_ref()
            .and_then(|path| crate::data_layout::data_root_of(path))
            .map(std::path::Path::to_path_buf)
        else {
            return Vec::new();
        };
        let Some(session) = self.conv_id.clone() else {
            return Vec::new();
        };
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            tokio::task::spawn_blocking(move || {
                crate::tools::tasks::read_session_todos(&root, &session)
            }),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
    }

    /// Shows an unfinished list that the history no longer has, as after a
    /// compaction. Otherwise only the count of steps without an update goes on.
    pub(super) async fn build_turn_start_todo_reminder(&mut self, trail: TodoTrail) -> Option<String> {
        self.todo_reminder.resume(&trail);
        if trail.since_update.is_some()
            || trail.since_reminder.is_some()
            || !self.todo_write_available_or_loadable()
        {
            return None;
        }
        let todos = self.read_session_todos().await;
        let reminder = format_stale_todo_reminder(&todos, None)?;
        self.todo_reminder.reset();
        Some(reminder)
    }

    pub(super) async fn build_stale_todo_turn_reminder(
        &mut self,
        called_todo_write: bool,
    ) -> Option<String> {
        let turns = self.todo_reminder.record_turn(called_todo_write)?;
        if !self.todo_write_available_or_loadable() {
            return None;
        }
        let todos = self.read_session_todos().await;
        format_stale_todo_reminder(&todos, Some(turns))
    }
}

#[cfg(test)]
mod todo_reminder_tests {
    use super::*;
    use crate::tools::tasks::TodoItem;

    #[test]
    fn todo_reminder_state_enforces_threshold_cooldown_and_reset() {
        let mut state = TodoReminderState::default();
        for _ in 0..(STALE_TODO_TURN_THRESHOLD - 1) {
            assert_eq!(state.record_turn(false), None);
        }
        assert_eq!(state.record_turn(false), Some(STALE_TODO_TURN_THRESHOLD));
        for _ in 0..STALE_TODO_COOLDOWN_TURNS {
            assert_eq!(state.record_turn(false), None);
        }
        assert_eq!(
            state.record_turn(false),
            Some(STALE_TODO_TURN_THRESHOLD + STALE_TODO_COOLDOWN_TURNS + 1)
        );
        // Updating todos resets both counter and cooldown.
        assert_eq!(state.record_turn(true), None);
        for _ in 0..(STALE_TODO_TURN_THRESHOLD - 1) {
            assert_eq!(state.record_turn(false), None);
        }
        assert_eq!(state.record_turn(false), Some(STALE_TODO_TURN_THRESHOLD));
    }

    #[test]
    fn the_count_of_steps_goes_on_in_the_next_turn() {
        let mut trail = TodoTrail::default();
        trail.step(true);
        for _ in 0..8 {
            trail.step(false);
        }
        let mut state = TodoReminderState::default();
        state.resume(&trail);
        assert_eq!((0..4).find_map(|_| state.record_turn(false)), Some(12));

        // A reminder of an earlier turn keeps its distance to the next one.
        for _ in 0..4 {
            trail.step(false);
        }
        trail.text(&format!("<system-reminder>\n{STALE_HEADER}1 incomplete"));
        for _ in 0..5 {
            trail.step(false);
        }
        state.resume(&trail);
        assert_eq!((0..6).find_map(|_| state.record_turn(false)), None);
        assert_eq!(state.record_turn(false), Some(24));
        trail.step(true);
        assert_eq!((trail.since_update, trail.since_reminder), (Some(0), None));
    }

    #[test]
    fn all_calls_of_one_request_are_one_step() {
        let call = |id: &str| json!({"id":id, "type":"function", "function":{"name":"Read", "arguments":"{}"}});
        let request = json!({"role":"assistant", "content":"", "tool_calls":[call("a"), call("b"), call("c")]});
        let openai: Vec<OpenAIMessage> =
            serde_json::from_value(json!([request, request, {"role":"assistant", "content":"Done"}])).unwrap();
        assert_eq!(TodoTrail::of_openai(&openai).steps, 2);

        let block = |id: &str| json!({"type":"tool_use", "id":id, "name":"Read", "input":{}});
        let request = json!({"role":"assistant", "content":[block("a"), block("b"), block("c")]});
        let anthropic: Vec<AnthropicMessage> = serde_json::from_value(json!([request, request])).unwrap();
        assert_eq!(TodoTrail::of_anthropic(&anthropic).steps, 2);
    }

    #[tokio::test]
    async fn a_new_message_shows_the_list_only_when_the_history_lost_it() {
        let root = tempfile::tempdir().unwrap();
        let (executor, _rx, _) = auto_permission_tests::executor(root.path(), "http://127.0.0.1:1");
        let session = uuid::Uuid::new_v4().to_string();
        let mut ex = executor.with_conv_id(session.clone());
        let tasks = root.path().join("data/data/session-tasks");
        std::fs::create_dir_all(&tasks).unwrap();
        let db = rusqlite::Connection::open(tasks.join(format!("{session}.sqlite3"))).unwrap();
        db.execute_batch(
            r#"CREATE TABLE deepseek_code_todo (singleton INTEGER PRIMARY KEY, body TEXT);
            INSERT INTO deepseek_code_todo VALUES (1, '[{"content":"Deploy","status":"pending"}]');"#,
        )
        .unwrap();
        let mut trail = TodoTrail::default();
        trail.step(true);
        assert!(ex.build_turn_start_todo_reminder(trail).await.is_none());
        let compacted = ex.build_turn_start_todo_reminder(TodoTrail::default()).await.unwrap();
        assert!(compacted.contains("- [pending] Deploy"));
        // The list just shown is in the history of the next message.
        let mut trail = TodoTrail::default();
        trail.text(&compacted);
        assert!(ex.build_turn_start_todo_reminder(trail).await.is_none());
    }

    #[test]
    fn format_stale_todo_reminder_skips_completed_and_formats_remaining() {
        assert_eq!(format_stale_todo_reminder(&[], Some(4)), None);
        assert_eq!(
            format_stale_todo_reminder(
                &[TodoItem {
                    content: "Done".into(),
                    status: "completed".into(),
                }],
                None,
            ),
            None
        );

        let todos = vec![
            TodoItem {
                content: "Check env".into(),
                status: "completed".into(),
            },
            TodoItem {
                content: "Build JAR".into(),
                status: "in_progress".into(),
            },
            TodoItem {
                content: "Verify login".into(),
                status: "pending".into(),
            },
        ];

        let turn_start = format_stale_todo_reminder(&todos, None).unwrap();
        assert!(turn_start.starts_with("<system-reminder>\n"));
        assert!(turn_start.contains("1/3 completed, 2 remaining"));
        assert!(turn_start.contains("- [in_progress] Build JAR"));
        assert!(turn_start.contains("- [pending] Verify login"));
        assert!(!turn_start.contains("Check env"));

        let mid_turn = format_stale_todo_reminder(&todos, Some(4)).unwrap();
        assert!(mid_turn.contains("2 incomplete item(s) (1/3 completed)"));
        assert!(mid_turn.contains("4 tool turn(s)"));
        assert!(mid_turn.contains("TodoWrite"));
    }

    #[test]
    fn detects_last_assistant_todo_write_and_merges_anthropic_reminder() {
        let mut anthropic_msgs = vec![
            AnthropicMessage {
                role: "assistant".into(),
                content: AnthropicContent::Blocks(vec![ContentBlock::ToolUse {
                    id: "1".into(),
                    name: "TodoWrite".into(),
                    input: serde_json::json!({"todos": []}),
                }]),
            },
            AnthropicMessage {
                role: "user".into(),
                content: AnthropicContent::Text("continue".into()),
            },
        ];
        assert_eq!(TodoTrail::of_anthropic(&anthropic_msgs).since_update, Some(0));
        append_anthropic_user_reminder(&mut anthropic_msgs, "<system-reminder>hi</system-reminder>".into());
        assert_eq!(anthropic_msgs.len(), 2);
        match &anthropic_msgs[1].content {
            AnthropicContent::Blocks(blocks) => assert_eq!(blocks.len(), 2),
            _ => panic!("expected merged user blocks"),
        }

        let openai_msgs = vec![
            OpenAIMessage {
                role: "assistant".into(),
                content: OpenAIContent::Text(String::new()),
                tool_calls: Some(vec![crate::native_engine::openai_client::OpenAIToolCall {
                    id: "call_1".into(),
                    call_type: "function".into(),
                    function: crate::native_engine::openai_client::FunctionCall {
                        name: "Bash".into(),
                        arguments: "{}".into(),
                    },
                }]),
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            },
            OpenAIMessage {
                role: "user".into(),
                content: OpenAIContent::Text("continue".into()),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            },
        ];
        assert_eq!(TodoTrail::of_openai(&openai_msgs), TodoTrail { steps: 1, ..Default::default() });

        let bash_todo_msgs = vec![
            OpenAIMessage {
                role: "assistant".into(),
                content: OpenAIContent::Text(String::new()),
                tool_calls: Some(vec![crate::native_engine::openai_client::OpenAIToolCall {
                    id: "call_2".into(),
                    call_type: "function".into(),
                    function: crate::native_engine::openai_client::FunctionCall {
                        name: "Bash".into(),
                        arguments: r#"{"command":"cargo test && dc-todo-write --completed done"}"#.into(),
                    },
                }]),
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            },
            OpenAIMessage {
                role: "user".into(),
                content: OpenAIContent::Text("continue".into()),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                provider_content: None,
            },
        ];
        assert_eq!(TodoTrail::of_openai(&bash_todo_msgs).since_update, Some(0));
    }

    #[test]
    fn deepseek_v4_1_cwd_switch_helpers_match_prefix_and_payload() {
        assert!(is_deepseek_v4_1_model("deepseek-v4.1-flash"));
        assert!(is_deepseek_v4_1_model("opencode-go::deepseek-v4.1-pro"));
        assert!(is_deepseek_v4_1_model("provider/DeepSeek-V4.1"));
        assert!(!is_deepseek_v4_1_model("deepseek-v3"));
        assert!(!is_deepseek_v4_1_model("claude-sonnet-4"));

        let switched = json!({"cwd": "D:\\repo\\HuLa", "cwd_changed": true, "exit_code": 0}).to_string();
        assert_eq!(extract_switched_cwd(&switched).as_deref(), Some("D:\\repo\\HuLa"));
        let unchanged = json!({"cwd": "D:\\repo\\HuLa", "exit_code": 0}).to_string();
        assert_eq!(extract_switched_cwd(&unchanged), None);

        let reminder = build_cwd_switch_reminder("D:\\repo\\HuLa");
        assert!(reminder.starts_with("<system-reminder>"));
        assert!(reminder.contains("D:\\repo\\HuLa"));
        assert!(reminder.ends_with("</system-reminder>"));
    }
}
