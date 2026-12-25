//! One JSON object per line in each direction.
use super::compact::{Known, Omitted};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Printed before the first frame. A login shell may print its own text first.
pub(crate) const READY: &str = "DEEPSEEK-CODE-REMOTE-AGENT 2";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Request {
    /// `client` stays the same when one client connects again.
    Hello { client: String },
    /// Sending the same ID again attaches to the running or finished call and
    /// never runs it twice.
    Call(Box<Call>),
    /// Stop the call and forget it. Answered with `Done`.
    Cancel { id: String },
    /// The result arrived; the agent need not keep it.
    Ack { id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Call {
    pub id: String,
    pub session: String,
    pub root: String,
    pub work: Work,
    /// Bytes of stdout and stderr the client already has.
    #[serde(default)]
    pub received: [u64; 2],
    /// The client understands `Output::text` and `Done::omitted`.
    #[serde(default)]
    pub compact: bool,
    /// What the client has saved of an earlier answer; see `compact`.
    #[serde(default, skip_serializing_if = "Known::is_empty")]
    pub known: Known,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Work {
    Tool {
        name: String,
        input: Value,
        /// The permission decision was made locally; the agent only needs the
        /// mode for its own command filter.
        mode: String,
        approved: bool,
        /// Full Access applies to commands on the host too.
        #[serde(default)]
        full_access: bool,
    },
    /// Facts, instructions and skills of the project for the model's prompt.
    Context,
    /// The folders below `root`, for choosing one.
    Folders,
    /// Paths for `@` completion.
    Files,
    /// The text of paths mentioned in a prompt.
    Mentions { paths: Vec<String>, limit: usize },
    /// What the file tree and the Git panel show; see `client::view`.
    View { name: String, root_id: String, path: String, query: String },
    /// The Git diff for `/diff`.
    Diff { staged: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "snake_case")]
pub(crate) enum Event {
    /// A new `instance` means the agent restarted and lost its calls.
    Hello { instance: String, home: String },
    Output {
        id: String,
        stream: usize,
        at: u64,
        data: String,
        /// `data` is the text itself, which compresses far better than Base64.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        text: bool,
    },
    Done {
        id: String,
        result: Result<Value, String>,
        #[serde(default, skip_serializing_if = "Omitted::is_empty")]
        omitted: Omitted,
    },
}
