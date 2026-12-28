//! Engine boundary shared by ACP and app-server. No process or storage backend.
use anyhow::{bail, Result};
use serde_json::Value;
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::{mpsc, oneshot},
};

/// One engine per connection. Each registered session gets its own `Session`
/// (use `()` for stateless engines), dropped on unload or disconnect. A durable
/// App Server can create the conversation before its first input.
/// Synchronous catalog and history methods run on the blocking pool.
pub trait Engine: Send + Sync + 'static {
    type Session: Default + Send + Sync;

    /// Stream events until the turn finishes. Read controls while waiting for
    /// permission, and drop outstanding reply receivers when the turn ends.
    fn turn(
        &self,
        session: &Self::Session,
        request: TurnRequest,
        events: Events,
        control: Controls,
    ) -> impl Future<Output = Result<Stop>> + Send;

    /// Stored user and assistant messages in chronological order, if saved.
    /// See [`answer_parts`] for how an answer's reasoning is ordered.
    fn history(&self, _id: &str) -> Result<Option<(Conversation, Vec<Value>)>> {
        Ok(None)
    }

    /// Override when the store supports a cheaper existence check.
    fn saved(&self, id: &str) -> bool {
        self.history(id).is_ok_and(|row| row.is_some())
    }

    fn sessions(&self) -> Result<Vec<Conversation>> {
        Ok(Vec::new())
    }
    fn models(&self) -> Models {
        Models::default()
    }

    /// Configuration only, not a health check. None for hosts without Auto.
    fn auto_classifier_configured(&self) -> Option<bool> {
        None
    }

    // Optional app-server storage operations.
    fn create_thread(&self, _id: &str, _cwd: &Path) -> Result<Option<String>> {
        Ok(None)
    }
    /// An immutable session instance, distinct even if the public ID is reused.
    fn thread_instance(&self, _id: &str) -> Result<Option<String>> {
        Ok(None)
    }
    fn thread_metadata(&self, _id: &str) -> Result<Option<(PathBuf, Value)>> {
        Ok(None)
    }
    fn save_thread_metadata(
        &self,
        _id: &str,
        _instance: Option<&str>,
        _git_info: &Value,
    ) -> Result<()> {
        Ok(())
    }
    /// The owner keeps this guard until the turn ends. A dead process loses it;
    /// the next owner must still fence a surviving worker via the claim token.
    fn lock_thread_queue(&self, _instance: &str) -> Result<std::fs::File> {
        bail!("Cannot lock thread queue")
    }
    /// None selects the connection-local queue. Durable engines return revision
    /// zero and null for an empty thread, even before its first user message.
    fn thread_queue(&self, _id: &str, _instance: Option<&str>) -> Result<Option<(i64, Value)>> {
        Ok(None)
    }
    /// Commit only if no other app-server has changed or claimed this queue.
    fn save_thread_queue(
        &self,
        _id: &str,
        _instance: &str,
        _revision: i64,
        _queue: &Value,
    ) -> Result<()> {
        bail!("Cannot save thread queue")
    }
    fn pause_thread_queue(&self, _id: &str, _instance: &str, _claim: Option<&Value>) -> Result<()> {
        bail!("Cannot pause thread queue")
    }
    fn projects(&self) -> Result<Vec<Project>> {
        Ok(Vec::new())
    }
    fn create_project(&self, _name: String, _root: PathBuf) -> Result<Project> {
        bail!("Cannot create projects")
    }
    fn fork(&self, _id: &str) -> Result<String> {
        bail!("Cannot fork sessions")
    }
    fn rename(&self, _id: &str, _name: &str) -> Result<()> {
        bail!("Cannot rename sessions")
    }
    fn archive(&self, _id: &str, _archived: bool) -> Result<()> {
        bail!("Cannot archive sessions")
    }

    // Optional session goals: work that goes on, turn after turn, until a
    // check finds the goal met.
    fn supports_goals(&self) -> bool {
        false
    }
    fn goal(&self, _id: &str) -> Result<Option<Goal>> {
        Ok(None)
    }
    /// Changes the goal of a saved session without starting a turn.
    fn update_goal(&self, _id: &str, _update: GoalUpdate) -> Result<()> {
        bail!("Cannot set goals")
    }
    /// Checks the active goal against the conversation. Returns what the next
    /// turn should do, or `None` when the goal no longer asks for one.
    /// Dropping the future gives up the check. `request.content` is unused.
    fn next_goal_step(
        &self,
        _session: &Self::Session,
        _request: TurnRequest,
    ) -> impl Future<Output = Result<Option<String>>> + Send {
        async { Ok(None) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Goal {
    pub objective: String,
    pub status: GoalStatus,
    pub tokens_used: u64,
    /// Unix milliseconds.
    pub started_ms: i64,
    pub finished_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalStatus {
    Active,
    Paused,
    /// The check found that it cannot be reached without the user.
    Blocked,
    Complete,
}

pub enum GoalUpdate {
    Set(String),
    Pause,
    Resume,
    Clear,
}

/// What a turn means for the session goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalTurn {
    /// The user's message is the new goal.
    Set,
    /// The user took a paused goal up again, with [`GoalUpdate::Resume`].
    Resume,
    /// The next step from [`Engine::next_goal_step`], not written by the user.
    Step,
}

impl GoalTurn {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Resume => "resume",
            Self::Step => "step",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        [Self::Set, Self::Resume, Self::Step]
            .into_iter()
            .find(|goal| goal.as_str() == value)
    }
}

/// One piece of a saved answer, in the order the model produced it.
pub enum AnswerPart<'a> {
    Thinking(&'a str),
    Call(&'a Value),
}

/// The reasoning and tool calls of a saved assistant message. `thinking_steps`
/// places each step's reasoning before the call it led to; a message without
/// them has its whole `thinking` first.
pub fn answer_parts(message: &Value) -> Vec<AnswerPart<'_>> {
    let text = |value: &'_ Value| value.as_str().is_some_and(|t| !t.trim().is_empty());
    let mut parts = Vec::new();
    let steps = message["thinking_steps"].as_array().map_or(&[][..], |s| s);
    if steps.is_empty() && text(&message["thinking"]) {
        parts.extend(message["thinking"].as_str().map(AnswerPart::Thinking));
    }
    let mut steps = steps.iter().filter(|step| text(&step["text"])).peekable();
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        while let Some(step) = steps.next_if(|step| step["before"] == call["id"]) {
            parts.extend(step["text"].as_str().map(AnswerPart::Thinking));
        }
        parts.push(AnswerPart::Call(call));
    }
    parts.extend(steps.filter_map(|step| step["text"].as_str().map(AnswerPart::Thinking)));
    parts
}

#[derive(Default)]
pub struct Models {
    pub entries: Vec<Model>,
    pub default: Option<String>,
    pub default_effort: Option<String>,
    /// Input modalities for a default model absent from `entries` (e.g. an alias).
    pub default_input: Option<Vec<String>>,
}

#[derive(Default)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub input: Option<Vec<String>>,
    /// Reasoning efforts by dcl name (`off` turns thinking off), empty for a
    /// model without a choice. `None` when the engine does not know.
    pub efforts: Option<Vec<String>>,
    /// The effort of a new conversation, resolved to one of `efforts`.
    pub default_effort: Option<String>,
}

#[derive(Default)]
pub struct Conversation {
    pub id: String,
    /// Bound by durable history reads, not exposed on the wire.
    pub instance: Option<String>,
    pub title: Option<String>,
    /// Qualified model ID, if known.
    pub model: Option<String>,
    /// Effort saved with the conversation, if any.
    pub effort: Option<String>,
    pub workspace_path: Option<String>,
    pub archived: bool,
    /// RFC 3339 timestamps.
    pub created_at: String,
    pub updated_at: String,
}

pub struct Project {
    pub id: String,
    pub name: String,
    pub folders: Vec<PathBuf>,
    pub created_at: String,
    pub updated_at: String,
}

pub type Events = mpsc::UnboundedSender<TurnEvent>;
pub type Controls = mpsc::UnboundedReceiver<Control>;

pub struct TurnRequest {
    pub cwd: PathBuf,
    pub session_id: String,
    /// Resume the saved conversation instead of creating it.
    pub resume: bool,
    pub model: Option<String>,
    /// `None` keeps the conversation's own effort; `default` clears it.
    pub effort: Option<String>,
    pub permission_mode: Option<String>,
    /// The host keeps manual tool approvals alive until answered or withdrawn.
    pub durable_approvals: bool,
    pub sandbox: Option<String>,
    /// SDK user message content: a string or text/`image_url` blocks.
    pub content: Value,
    /// Private admission data, committed atomically with the native input.
    pub app_input: Option<Value>,
    pub goal: Option<GoalTurn>,
}

pub enum TurnEvent {
    Text(String),
    Thinking(String),
    ToolStart {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        failed: bool,
        output: String,
    },
    /// A tool waits for approval. The reply closes when the turn ends
    /// without an answer.
    Permission {
        id: String,
        name: String,
        input: Value,
        reply: oneshot::Sender<Verdict>,
    },
}

/// A client's answer to a tool approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Deny,
    /// Allow this call only.
    Once,
    /// Allow this call, and calls like it for the rest of the session.
    Session,
}

pub enum Control {
    /// Interrupt the turn so it is recorded as cancelled.
    Cancel,
    /// Add a user message to the running turn.
    Steer(Value, Option<Value>),
    /// Confirm only after the running engine has applied the new policy.
    SetPermissionMode {
        mode: String,
        reply: oneshot::Sender<Result<()>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    EndTurn,
    MaxTokens,
    Cancelled,
}

/// Plain text of stored content: a string or the text blocks of an array.
pub fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

/// Shell results arrive as a JSON document; show stdout/stderr like a terminal.
pub fn tool_output(output: &str) -> String {
    shell_result(output).map_or_else(|| output.to_owned(), |(text, _)| text)
}

pub fn shell_result(output: &str) -> Option<(String, Option<i64>)> {
    let value = serde_json::from_str::<Value>(output).ok()?;
    value.get("exit_code")?;
    let stdout = value["stdout"].as_str().unwrap_or("");
    let stderr = value["stderr"].as_str().unwrap_or("");
    Some((format!("{stdout}{stderr}"), value["exit_code"].as_i64()))
}

/// Run a synchronous store operation without blocking the connection's reader.
pub async fn blocking<E: Engine, T: Send + 'static>(
    engine: &Arc<E>,
    work: impl FnOnce(&E) -> Result<T> + Send + 'static,
) -> Result<T> {
    let engine = Arc::clone(engine);
    tokio::task::spawn_blocking(move || work(&engine)).await?
}

pub async fn saved<E: Engine>(engine: &Arc<E>, id: &str) -> bool {
    let id = id.to_owned();
    blocking(engine, move |engine| Ok(engine.saved(&id)))
        .await
        .unwrap_or(false)
}

/// Ordered JSONL output. Flush each frame, even while the peer keeps input open.
pub async fn write_lines(output: impl AsyncWrite, mut rx: mpsc::UnboundedReceiver<Value>) {
    tokio::pin!(output);
    while let Some(value) = rx.recv().await {
        let line = format!("{value}\n");
        if output.write_all(line.as_bytes()).await.is_err() || output.flush().await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shell_results_show_terminal_output() {
        let shell = r#"{"exit_code":2,"stdout":"hi\n","stderr":"oops\n"}"#;
        assert_eq!(tool_output(shell), "hi\noops\n");
        assert_eq!(
            shell_result(shell),
            Some(("hi\noops\n".to_owned(), Some(2)))
        );
        assert_eq!(tool_output("plain"), "plain");
        assert_eq!(shell_result(r#"{"other":1}"#), None);
    }

    #[test]
    fn stored_content_text_joins_text_blocks() {
        assert_eq!(content_text(&json!("plain")), "plain");
        assert_eq!(
            content_text(
                &json!([{"type":"text","text":"a"},{"type":"image_url"},{"type":"text","text":"b"}])
            ),
            "a\n\nb"
        );
        assert_eq!(content_text(&json!(null)), "");
    }
}
