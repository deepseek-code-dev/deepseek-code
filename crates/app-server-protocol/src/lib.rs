//! Codex-compatible JSONL messages. Unlike ACP, these have no `jsonrpc` field.
//! Payloads default to JSON values so clients can handle extensions losslessly.
use serde::{Deserialize, Serialize};
pub use serde_json::{self, json, Value};

/// Version reported by `initialize` and `thread.cliVersion`, not an extra wire field.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INTERNAL_ERROR: i64 = -32603;

/// Client requests and notifications, server approval requests and streamed events.
pub mod method {
    pub const INITIALIZE: &str = "initialize";
    pub const INITIALIZED: &str = "initialized";
    pub const ACCOUNT_READ: &str = "account/read";
    pub const MODEL_LIST: &str = "model/list";
    /// A dcl extension: the modes `permissionMode` accepts.
    pub const PERMISSION_MODE_LIST: &str = "permissionMode/list";
    pub const PROJECT_LIST: &str = "project/list";
    pub const PROJECT_CREATE: &str = "project/create";
    pub const THREAD_START: &str = "thread/start";
    pub const THREAD_RESUME: &str = "thread/resume";
    pub const THREAD_FORK: &str = "thread/fork";
    pub const THREAD_LIST: &str = "thread/list";
    pub const THREAD_LOADED_LIST: &str = "thread/loaded/list";
    pub const THREAD_METADATA_UPDATE: &str = "thread/metadata/update";
    pub const THREAD_COMPACT_START: &str = "thread/compact/start";
    pub const THREAD_QUEUE_LIST: &str = "thread/queue/list";
    pub const THREAD_QUEUE_ADD: &str = "thread/queue/add";
    pub const THREAD_QUEUE_UPDATE: &str = "thread/queue/update";
    pub const THREAD_QUEUE_DELETE: &str = "thread/queue/delete";
    pub const THREAD_QUEUE_REORDER: &str = "thread/queue/reorder";
    pub const THREAD_QUEUE_START: &str = "thread/queue/start";
    pub const THREAD_QUEUE_CHANGED: &str = "thread/queue/changed";
    pub const THREAD_READ: &str = "thread/read";
    pub const THREAD_TURNS_LIST: &str = "thread/turns/list";
    pub const THREAD_NAME_SET: &str = "thread/name/set";
    pub const THREAD_ARCHIVE: &str = "thread/archive";
    pub const THREAD_UNARCHIVE: &str = "thread/unarchive";
    pub const THREAD_UNSUBSCRIBE: &str = "thread/unsubscribe";
    pub const THREAD_GOAL_GET: &str = "thread/goal/get";
    pub const THREAD_GOAL_SET: &str = "thread/goal/set";
    pub const THREAD_GOAL_CLEAR: &str = "thread/goal/clear";
    pub const THREAD_GOAL_UPDATED: &str = "thread/goal/updated";
    pub const THREAD_GOAL_CLEARED: &str = "thread/goal/cleared";
    pub const THREAD_SETTINGS_UPDATE: &str = "thread/settings/update";
    pub const TURN_START: &str = "turn/start";
    pub const TURN_STEER: &str = "turn/steer";
    pub const TURN_INTERRUPT: &str = "turn/interrupt";
    pub const COMMAND_APPROVAL: &str = "item/commandExecution/requestApproval";
    pub const FILE_APPROVAL: &str = "item/fileChange/requestApproval";
    pub const REQUEST_RESOLVED: &str = "serverRequest/resolved";
    pub const THREAD_STARTED: &str = "thread/started";
    pub const THREAD_CLOSED: &str = "thread/closed";
    pub const THREAD_ARCHIVED: &str = "thread/archived";
    pub const THREAD_UNARCHIVED: &str = "thread/unarchived";
    pub const THREAD_NAME_UPDATED: &str = "thread/name/updated";
    pub const THREAD_SETTINGS_UPDATED: &str = "thread/settings/updated";
    pub const THREAD_STATUS_CHANGED: &str = "thread/status/changed";
    pub const TURN_STARTED: &str = "turn/started";
    pub const TURN_COMPLETED: &str = "turn/completed";
    pub const ITEM_STARTED: &str = "item/started";
    pub const ITEM_COMPLETED: &str = "item/completed";
    pub const AGENT_MESSAGE_DELTA: &str = "item/agentMessage/delta";
    pub const REASONING_DELTA: &str = "item/reasoning/textDelta";
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Message {
    Request(Request),
    Response(Response),
    Notification(Notification),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request<P = Value> {
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: P,
}

impl<P> Request<P> {
    pub fn new(id: impl Into<Value>, method: &str, params: P) -> Self {
        Self {
            id: id.into(),
            method: method.to_owned(),
            params,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification<P = Value> {
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<P>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response<T = Value> {
    pub id: Value,
    #[serde(flatten)]
    pub outcome: Outcome<T>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Outcome<T> {
    Success { result: T },
    Failure { error: RpcError },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl<T> Response<T> {
    pub fn new(id: Value, result: Result<T, (i64, String)>) -> Self {
        let outcome = match result {
            Ok(result) => Outcome::Success { result },
            Err((code, message)) => Outcome::Failure {
                error: RpcError { code, message },
            },
        };
        Self { id, outcome }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResponse {
    pub user_agent: String,
    pub codex_home: String,
    pub platform_family: String,
    pub platform_os: String,
}

/// Common input to `turn/start` and `turn/steer`. Keep settings and new
/// options (including `expectedTurnId`) without narrowing the accepted JSON.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnParams {
    pub thread_id: String,
    pub input: Vec<Value>,
    #[serde(flatten)]
    pub options: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedSubmission {
    pub id: String,
    pub input: Vec<Value>,
    pub client_user_message_id: String,
    pub responsesapi_client_metadata: Option<std::collections::HashMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub id: String,
    pub root_turn_id: Option<String>,
    pub items: Vec<Value>,
    pub items_view: String,
    pub status: String,
    pub error: Option<Value>,
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnStartResponse {
    pub turn: Turn,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnNotification {
    pub thread_id: String,
    pub turn: Turn,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalResponse {
    pub decision: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguish_requests_notifications_errors_and_null_results() {
        for frame in [
            json!({"id":0,"method":"turn/start","params":{"threadId":"t","input":[]}}),
            json!({"id":"a","method":"item/fileChange/requestApproval","params":{"itemId":"i"}}),
            json!({"method":"initialized"}),
            json!({"method":"item/started","params":{"newField":42}}),
            json!({"id":"a","result":null}),
            json!({"id":null,"error":{"code":-32700,"message":"Parse error"}}),
        ] {
            let message: Message = serde_json::from_value(frame.clone()).unwrap();
            assert_eq!(json!(message), frame);
        }
    }

    #[test]
    fn typed_turn_preserves_extensions_and_wire_names() {
        let frame = json!({"id":"x","method":"turn/steer","params":{"threadId":"t","input":[{"type":"text","text":"go"}],"expectedTurnId":"turn"}});
        let request: Request<TurnParams> = serde_json::from_value(frame.clone()).unwrap();
        assert_eq!(request.method, method::TURN_STEER);
        assert_eq!(request.params.options["expectedTurnId"], "turn");
        assert_eq!(json!(request), frame);
    }
}
