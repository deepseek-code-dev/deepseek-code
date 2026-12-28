//! An Agent Client Protocol (ACP) server over a pair of asynchronous streams.
//!
//! ACP clients (Zed, ds-harness-remote, ...) speak JSON-RPC 2.0. Each
//! prompt runs one turn on the supplied [`Engine`].
//!
//! Supported: `initialize`, `authenticate`, `session/new`, `session/load`,
//! `session/list`, `session/prompt`, `session/cancel`, `session/set_model`.
//! Agent output is streamed through `session/update` (`agent_message_chunk`,
//! `agent_thought_chunk`, `tool_call`, `tool_call_update`); `session/load`
//! replays the saved conversation with the same updates plus
//! `user_message_chunk`. Tool approvals go through `session/request_permission`
//! (allow once, allow for session or reject). Cancelling interrupts the running turn.
use anyhow::Result;
pub use deepseek_code_headless as headless;
use headless::{
    answer_parts, blocking, content_text, tool_output, AnswerPart, Control, Engine, Model, Stop,
    TurnEvent, Verdict,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicI64, Ordering},
        Arc,
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader},
    sync::{mpsc, oneshot, Mutex},
};

pub const PROTOCOL_VERSION: i64 = 1;
/// Sessions per `session/list` page.
const LIST_PAGE: usize = 100;

#[derive(Default)]
pub struct Options {
    pub permission_mode: Option<String>,
    pub model: Option<String>,
}

struct Session<S> {
    cwd: PathBuf,
    /// Model chosen with `session/set_model` (or `DCL_ACP_MODEL`), passed as `-m`.
    model: Mutex<Option<String>>,
    /// The model a turn uses when none was chosen: the configured default for
    /// a new session, the saved model for a loaded one.
    default_model: Option<String>,
    /// Controls the running turn, if any.
    control: Mutex<Option<mpsc::UnboundedSender<Control>>>,
    worker: S,
}

struct Server<E: Engine> {
    engine: Arc<E>,
    options: Options,
    out: mpsc::UnboundedSender<Value>,
    sessions: Mutex<HashMap<String, Arc<Session<E::Session>>>>,
    /// Responses to requests this agent sent to the client (permission prompts).
    pending: Mutex<HashMap<i64, oneshot::Sender<Value>>>,
    next_id: AtomicI64,
    disconnected: AtomicBool,
}

type RpcResult = Result<Value, (i64, String)>;

/// Serve one connection until EOF. The streams may be borrowed or pinned.
pub async fn serve<E: Engine>(
    engine: E,
    options: Options,
    input: impl AsyncRead,
    output: impl AsyncWrite,
) -> Result<()> {
    let (out, rx) = mpsc::unbounded_channel();
    let server = Arc::new(Server {
        engine: Arc::new(engine),
        options,
        out,
        sessions: Mutex::default(),
        pending: Mutex::default(),
        next_id: AtomicI64::new(1),
        disconnected: AtomicBool::new(false),
    });
    tokio::join!(read(server, input), headless::write_lines(output, rx)).0
}

async fn read<E: Engine>(server: Arc<Server<E>>, input: impl AsyncRead) -> Result<()> {
    tokio::pin!(input);
    let mut lines = BufReader::new(input).lines();
    let result = loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break Ok(()),
            Err(error) => break Err(error.into()),
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            server.send(error_response(Value::Null, -32700, "Parse error"));
            continue;
        };
        if message.get("method").is_some() {
            let server = server.clone();
            tokio::spawn(async move { server.dispatch(message).await });
        } else if let Some(id) = message["id"].as_i64() {
            if let Some(tx) = server.pending.lock().await.remove(&id) {
                let _ = tx.send(message);
            }
        }
    };
    // Stop every running turn and flush output before returning to the host.
    server.disconnected.store(true, Ordering::Release);
    for session in server.sessions.lock().await.values() {
        if let Some(control) = session.control.lock().await.take() {
            let _ = control.send(Control::Cancel);
        }
    }
    result
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn invalid(message: &str) -> (i64, String) {
    (-32602, message.to_owned())
}

fn internal(error: impl std::fmt::Display) -> (i64, String) {
    (-32603, error.to_string())
}

impl<E: Engine> Server<E> {
    fn send(&self, value: Value) {
        let _ = self.out.send(value);
    }

    fn notify(&self, session_id: &str, update: Value) {
        self.send(json!({
            "jsonrpc":"2.0","method":"session/update",
            "params":{"sessionId":session_id,"update":update}
        }));
    }

    async fn dispatch(self: Arc<Self>, message: Value) {
        let method = message["method"].as_str().unwrap_or("").to_owned();
        let params = message["params"].clone();
        let id = message.get("id").cloned();
        let result = match method.as_str() {
            "initialize" => Ok(self.initialize()),
            "authenticate" => Ok(json!({})),
            "session/new" => self.new_session(&params).await,
            "session/load" => self.load_session(&params).await,
            "session/list" => self.list_sessions(&params).await,
            "session/prompt" => self.prompt(&params).await,
            "session/cancel" => {
                self.cancel(&params).await;
                Ok(Value::Null)
            }
            "session/set_model" => self.set_model(&params).await,
            other => Err((-32601, format!("Method not found: {other}"))),
        };
        // Notifications carry no id and get no response.
        let Some(id) = id else { return };
        self.send(match result {
            Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
            Err((code, message)) => error_response(id, code, &message),
        });
    }

    fn initialize(&self) -> Value {
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": {"list": {}},
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": true},
                "mcpCapabilities": {"http": false, "sse": false}
            },
            "agentInfo": {"name": "deepseek-code", "title": "DeepSeek Code", "version": env!("CARGO_PKG_VERSION")},
            "authMethods": []
        })
    }

    /// Enabled models plus the one a new session would use, read fresh so a
    /// provider configured while the server runs shows up in the next session.
    async fn register(&self, id: String, cwd: PathBuf, default_model: Option<String>) -> RpcResult {
        let models = blocking(&self.engine, |engine| Ok(engine.models()))
            .await
            .unwrap_or_default();
        let session = Arc::new(Session {
            cwd,
            model: Mutex::new(self.options.model.clone()),
            default_model: default_model.or(models.default),
            control: Mutex::new(None),
            worker: Default::default(),
        });
        let current = session
            .model
            .lock()
            .await
            .clone()
            .or_else(|| session.default_model.clone());
        self.sessions.lock().await.insert(id.clone(), session);
        let mut result = json!({"sessionId": id});
        if let Some(models) = models_state(&models.entries, current.as_deref()) {
            result["models"] = models;
        }
        Ok(result)
    }

    async fn new_session(&self, params: &Value) -> RpcResult {
        let cwd = directory(params)?;
        self.register(uuid::Uuid::new_v4().to_string(), cwd, None)
            .await
    }

    async fn load_session(&self, params: &Value) -> RpcResult {
        let cwd = directory(params)?;
        let id = params["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid("sessionId is required"))?
            .to_owned();
        if let Some(live) = self.sessions.lock().await.get(&id) {
            if live.control.lock().await.is_some() {
                return Err((-32000, "A prompt is running in this session".to_owned()));
            }
        }
        let lookup = id.clone();
        let (row, messages) = blocking(&self.engine, move |engine| engine.history(&lookup))
            .await
            .map_err(|error| internal(format!("{error:#}")))?
            .ok_or_else(|| invalid("Unknown sessionId"))?;
        // The saved conversation must be replayed before the response.
        for update in history_updates(&messages) {
            self.notify(&id, update);
        }
        let mut result = self.register(id, cwd, row.model).await?;
        result
            .as_object_mut()
            .map(|fields| fields.remove("sessionId"));
        Ok(result)
    }

    async fn list_sessions(&self, params: &Value) -> RpcResult {
        let cwd = match params["cwd"].as_str() {
            Some(path) => {
                let path = Path::new(path);
                if !path.is_absolute() {
                    return Err(invalid("cwd must be an absolute path"));
                }
                Some(canonical(path))
            }
            None => None,
        };
        let offset = match params["cursor"].as_str() {
            Some(cursor) => cursor
                .parse::<usize>()
                .map_err(|_| invalid("Invalid cursor"))?,
            None => 0,
        };
        let rows = blocking(&self.engine, Engine::sessions)
            .await
            .map_err(|error| internal(format!("{error:#}")))?;
        let entries = rows
            .into_iter()
            .filter(|row| !row.archived)
            .filter_map(|row| {
                let path = row
                    .workspace_path
                    .as_deref()
                    .map(Path::new)
                    .filter(|path| path.is_absolute())?;
                Some(SessionEntry {
                    id: row.id,
                    cwd: canonical(path),
                    title: row.title.filter(|title| !title.trim().is_empty()),
                    updated_at: row.updated_at,
                })
            })
            .collect();
        Ok(session_page(entries, cwd.as_deref(), offset))
    }

    async fn session(
        &self,
        params: &Value,
    ) -> Result<(String, Arc<Session<E::Session>>), (i64, String)> {
        let id = params["sessionId"].as_str().unwrap_or("").to_owned();
        let session = self.sessions.lock().await.get(&id).cloned();
        session
            .map(|session| (id, session))
            .ok_or_else(|| invalid("Unknown sessionId"))
    }

    async fn set_model(&self, params: &Value) -> RpcResult {
        let (_, session) = self.session(params).await?;
        let model = params["modelId"]
            .as_str()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| invalid("modelId is required"))?;
        *session.model.lock().await = Some(model.to_owned());
        Ok(json!({}))
    }

    async fn cancel(&self, params: &Value) {
        if let Ok((_, session)) = self.session(params).await {
            if let Some(control) = session.control.lock().await.take() {
                let _ = control.send(Control::Cancel);
            }
        }
    }

    async fn prompt(self: &Arc<Self>, params: &Value) -> RpcResult {
        let (id, session) = self.session(params).await?;
        let text = prompt_text(&params["prompt"]);
        if text.trim().is_empty() {
            return Err(invalid("prompt has no text content"));
        }
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        {
            let mut slot = session.control.lock().await;
            if slot.is_some() {
                return Err((
                    -32000,
                    "A prompt is already running for this session".to_owned(),
                ));
            }
            // EOF can precede registration when the last line was buffered.
            if self.disconnected.load(Ordering::Acquire) {
                let _ = control_tx.send(Control::Cancel);
            }
            *slot = Some(control_tx);
        }
        let outcome = self.run_turn(&id, &session, text, control_rx).await;
        session.control.lock().await.take();
        match outcome {
            Ok(Stop::EndTurn) => Ok(json!({"stopReason": "end_turn"})),
            Ok(Stop::MaxTokens) => Ok(json!({"stopReason": "max_tokens"})),
            Ok(Stop::Cancelled) => Ok(json!({"stopReason": "cancelled"})),
            Err(error) => Err(internal(format!("{error:#}"))),
        }
    }

    async fn run_turn(
        self: &Arc<Self>,
        id: &str,
        session: &Session<E::Session>,
        text: String,
        control: mpsc::UnboundedReceiver<Control>,
    ) -> Result<Stop> {
        let request = headless::TurnRequest {
            cwd: session.cwd.clone(),
            session_id: id.to_owned(),
            resume: headless::saved(&self.engine, id).await,
            model: session.model.lock().await.clone(),
            effort: None,
            permission_mode: self.options.permission_mode.clone(),
            durable_approvals: false,
            sandbox: None,
            content: json!(text),
            app_input: None,
            goal: None,
        };
        let (events_tx, mut events) = mpsc::unbounded_channel();
        let turn = self
            .engine
            .turn(&session.worker, request, events_tx, control);
        tokio::pin!(turn);
        let mut announced: HashSet<String> = HashSet::new();
        let outcome = loop {
            tokio::select! {
                biased;
                Some(event) = events.recv() => self.forward(id, event, &mut announced),
                outcome = &mut turn => break outcome,
            }
        };
        while let Ok(event) = events.try_recv() {
            self.forward(id, event, &mut announced);
        }
        outcome
    }

    /// Streams one turn event to the client as a `session/update`.
    fn forward(self: &Arc<Self>, id: &str, event: TurnEvent, announced: &mut HashSet<String>) {
        match event {
            TurnEvent::Text(delta) => self.notify(id, text_update("agent_message_chunk", &delta)),
            TurnEvent::Thinking(delta) => {
                self.notify(id, text_update("agent_thought_chunk", &delta))
            }
            TurnEvent::ToolStart {
                id: call,
                name,
                input,
            } => {
                if announced.insert(call.clone()) {
                    self.notify(id, tool_call(&call, &name, &input));
                }
            }
            TurnEvent::ToolResult {
                id: call,
                failed,
                output,
            } => self.notify(id, tool_result(&call, failed, &output)),
            TurnEvent::Permission {
                id: call,
                name,
                input,
                reply,
            } => {
                if announced.insert(call.clone()) {
                    self.notify(id, tool_call(&call, &name, &input));
                }
                // The turn keeps streaming and stays cancellable while the client decides.
                let server = self.clone();
                let session_id = id.to_owned();
                tokio::spawn(async move {
                    let mut reply = reply;
                    let request_id = server.next_id.fetch_add(1, Ordering::Relaxed);
                    tokio::select! {
                        verdict = server.ask_permission(request_id, &session_id, &call, &name, &input) => {
                            let _ = reply.send(verdict);
                        }
                        // The turn ended (cancelled) before the client answered.
                        _ = reply.closed() => {
                            server.pending.lock().await.remove(&request_id);
                        }
                    }
                });
            }
        }
    }

    /// Asks the client to approve one tool call; any failure counts as a rejection.
    async fn ask_permission(
        &self,
        request_id: i64,
        session_id: &str,
        call: &str,
        name: &str,
        input: &Value,
    ) -> Verdict {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(request_id, tx);
        self.send(json!({
            "jsonrpc":"2.0","id":request_id,"method":"session/request_permission",
            "params":{
                "sessionId":session_id,
                "toolCall":{"toolCallId":call,"title":tool_title(name, input),"kind":tool_kind(name),
                            "status":"pending","rawInput":input},
                "options":[
                    {"optionId":"allow_once","name":"Allow","kind":"allow_once"},
                    {"optionId":"allow_always","name":"Allow for this session","kind":"allow_always"},
                    {"optionId":"reject_once","name":"Reject","kind":"reject_once"}
                ]
            }
        }));
        let Ok(response) = rx.await else {
            return Verdict::Deny;
        };
        let outcome = &response["result"]["outcome"];
        if outcome["outcome"] != "selected" {
            return Verdict::Deny;
        }
        match outcome["optionId"].as_str() {
            Some("allow_once") => Verdict::Once,
            Some("allow_always") => Verdict::Session,
            _ => Verdict::Deny,
        }
    }
}

fn directory(params: &Value) -> Result<PathBuf, (i64, String)> {
    params["cwd"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir())
        .ok_or_else(|| invalid("cwd must be an existing absolute directory"))
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

/// The ACP `models` state; the current model is listed even when it is not
/// a catalog entry (an alias or a temporary provider).
fn models_state(catalog: &[Model], current: Option<&str>) -> Option<Value> {
    let current = current
        .map(str::to_owned)
        .or_else(|| catalog.first().map(|model| model.id.clone()))?;
    let mut available: Vec<Value> = catalog
        .iter()
        .map(|model| json!({"modelId": model.id, "name": model.name}))
        .collect();
    if !catalog.iter().any(|model| model.id == current) {
        available.insert(0, json!({"modelId": current, "name": current}));
    }
    Some(json!({"currentModelId": current, "availableModels": available}))
}

struct SessionEntry {
    id: String,
    cwd: PathBuf,
    title: Option<String>,
    updated_at: String,
}

/// Newest first, optionally limited to one directory, `LIST_PAGE` per page.
fn session_page(mut entries: Vec<SessionEntry>, cwd: Option<&Path>, offset: usize) -> Value {
    entries.retain(|entry| cwd.is_none_or(|cwd| entry.cwd == cwd));
    let time = |entry: &SessionEntry| {
        chrono::DateTime::parse_from_rfc3339(&entry.updated_at)
            .map(|t| t.timestamp_millis())
            .unwrap_or(0)
    };
    entries.sort_by(|a, b| time(b).cmp(&time(a)).then_with(|| a.id.cmp(&b.id)));
    let total = entries.len();
    let sessions: Vec<Value> = entries
        .into_iter()
        .skip(offset)
        .take(LIST_PAGE)
        .map(|entry| {
            let mut session =
                json!({"sessionId": entry.id, "cwd": entry.cwd, "updatedAt": entry.updated_at});
            if let Some(title) = entry.title {
                session["title"] = json!(title);
            }
            session
        })
        .collect();
    let next = offset + LIST_PAGE;
    json!({"sessions": sessions, "nextCursor": (next < total).then(|| next.to_string())})
}

/// `session/update` payloads that replay a saved conversation: user text,
/// then for each answer its reasoning, tool calls with results, and text.
fn history_updates(messages: &[Value]) -> Vec<Value> {
    let mut updates = Vec::new();
    for message in messages {
        if message["is_compact_boundary"].as_bool().unwrap_or(false) {
            continue;
        }
        match message["role"].as_str().unwrap_or("") {
            "user" => {
                let text = content_text(&message["content"]);
                if !text.trim().is_empty() {
                    updates.push(text_update("user_message_chunk", &text));
                }
            }
            "assistant" => {
                for part in answer_parts(message) {
                    let call = match part {
                        AnswerPart::Call(call) => call,
                        AnswerPart::Thinking(text) => {
                            updates.push(text_update("agent_thought_chunk", text));
                            continue;
                        }
                    };
                    // The same id the live turn streamed, so a client can match them.
                    let id = call["id"].as_str().unwrap_or("");
                    let name = call["name"].as_str().unwrap_or("tool");
                    updates.push(tool_call(id, name, &call["input"]));
                    // A call without a result never finished.
                    let failed = call["status"] != "done";
                    updates.push(tool_result(
                        id,
                        failed,
                        call["result"].as_str().unwrap_or(""),
                    ));
                }
                let text = content_text(&message["content"]);
                if !text.trim().is_empty() {
                    updates.push(text_update("agent_message_chunk", &text));
                }
            }
            _ => {}
        }
    }
    updates
}

fn text_update(kind: &str, text: &str) -> Value {
    json!({"sessionUpdate":kind,"content":{"type":"text","text":text}})
}

fn prompt_text(blocks: &Value) -> String {
    let mut parts = Vec::new();
    for block in blocks.as_array().into_iter().flatten() {
        match block["type"].as_str().unwrap_or("") {
            "text" => parts.extend(block["text"].as_str().map(str::to_owned)),
            "resource_link" => parts.extend(
                block["uri"]
                    .as_str()
                    .map(|uri| format!("@{}", uri.trim_start_matches("file://"))),
            ),
            "resource" => {
                let resource = &block["resource"];
                if let Some(text) = resource["text"].as_str() {
                    let uri = resource["uri"].as_str().unwrap_or("context");
                    parts.push(format!("<context uri=\"{uri}\">\n{text}\n</context>"));
                }
            }
            _ => {}
        }
    }
    parts.join("\n\n")
}

fn tool_kind(name: &str) -> &'static str {
    match name {
        "Read" | "NotebookRead" => "read",
        "Glob" | "Grep" | "LS" => "search",
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "ApplyPatch" => "edit",
        "Bash" | "BashOutput" | "KillShell" => "execute",
        "WebFetch" | "WebSearch" => "fetch",
        "Task" | "Agent" | "TodoWrite" | "ExitPlanMode" => "think",
        _ => "other",
    }
}

fn tool_title(name: &str, input: &Value) -> String {
    let detail = [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
    ]
    .iter()
    .find_map(|key| input[*key].as_str())
    .map(|value| {
        value
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(120)
            .collect::<String>()
    });
    match detail {
        Some(detail) if !detail.is_empty() => format!("{name}: {detail}"),
        _ => name.to_owned(),
    }
}

fn tool_call(call: &str, name: &str, input: &Value) -> Value {
    json!({
        "sessionUpdate":"tool_call","toolCallId":call,"title":tool_title(name, input),
        "kind":tool_kind(name),"status":"in_progress","rawInput":input
    })
}

fn tool_result(call: &str, failed: bool, output: &str) -> Value {
    json!({
        "sessionUpdate":"tool_call_update","toolCallId":call,
        "status": if failed {"failed"} else {"completed"},
        "content": [{"type":"content","content":{"type":"text","text":tool_output(output)}}]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn eof_interrupts_a_buffered_prompt_and_flushes_the_response() {
        use tokio::io::{duplex, split, AsyncWriteExt};
        struct Fake;
        impl Engine for Fake {
            type Session = ();

            async fn turn(
                &self,
                _: &(),
                request: headless::TurnRequest,
                _: headless::Events,
                mut control: headless::Controls,
            ) -> Result<Stop> {
                assert!(!request.resume);
                assert!(matches!(control.try_recv(), Ok(Control::Cancel)));
                Ok(Stop::Cancelled)
            }
        }

        let (peer, client) = duplex(4096);
        let (read, write) = split(peer);
        let server = tokio::spawn(serve(Fake, Options::default(), read, write));
        let (read, mut write) = split(client);
        let mut lines = BufReader::new(read).lines();
        let new = json!({"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":std::env::current_dir().unwrap()}});
        write
            .write_all(format!("{new}\n").as_bytes())
            .await
            .unwrap();
        let result: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let prompt = json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{
            "sessionId":result["result"]["sessionId"],"prompt":[{"type":"text","text":"go"}]
        }});
        write
            .write_all(format!("{prompt}\n").as_bytes())
            .await
            .unwrap();
        write.shutdown().await.unwrap();
        server.await.unwrap().unwrap();
        let done: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(done["result"]["stopReason"], "cancelled");
    }

    #[test]
    fn prompt_text_joins_text_and_context() {
        let blocks = json!([
            {"type":"text","text":"read this"},
            {"type":"resource_link","uri":"file:///tmp/a.rs","name":"a.rs"},
            {"type":"resource","resource":{"uri":"file:///tmp/b.rs","text":"fn b() {}"}},
            {"type":"image","data":"x","mimeType":"image/png"}
        ]);
        let text = prompt_text(&blocks);
        assert!(text.starts_with("read this\n\n@/tmp/a.rs\n\n<context uri=\"file:///tmp/b.rs\">"));
        assert!(text.contains("fn b() {}"));
    }

    #[test]
    fn tool_metadata_maps_to_acp_kinds() {
        assert_eq!(tool_kind("Bash"), "execute");
        assert_eq!(tool_kind("Edit"), "edit");
        assert_eq!(tool_kind("ApplyPatch"), "edit");
        assert_eq!(tool_kind("Mystery"), "other");
        assert_eq!(
            tool_title("Bash", &json!({"command":"echo hi\nmore"})),
            "Bash: echo hi"
        );
        assert_eq!(tool_title("Task", &json!({})), "Task");
    }

    #[test]
    fn models_state_keeps_the_current_model_listed() {
        let catalog = vec![Model {
            id: "ds::flash".to_owned(),
            name: "Flash".to_owned(),
            ..Default::default()
        }];
        let state = models_state(&catalog, Some("ds::flash")).unwrap();
        assert_eq!(state["currentModelId"], "ds::flash");
        assert_eq!(state["availableModels"].as_array().unwrap().len(), 1);
        let alias = models_state(&catalog, Some("sonnet")).unwrap();
        assert_eq!(
            alias["availableModels"][0],
            json!({"modelId":"sonnet","name":"sonnet"})
        );
        assert_eq!(
            models_state(&catalog, None).unwrap()["currentModelId"],
            "ds::flash"
        );
        assert!(models_state(&[], None).is_none());
    }

    fn entry(id: &str, cwd: &str, updated: &str) -> SessionEntry {
        SessionEntry {
            id: id.into(),
            cwd: cwd.into(),
            title: Some(format!("title {id}")),
            updated_at: updated.into(),
        }
    }

    #[test]
    fn session_pages_are_newest_first_and_filtered_by_directory() {
        let entries = vec![
            entry("old", "/a", "2026-12-01T00:00:00+00:00"),
            entry("new", "/a", "2026-12-03T00:00:00+00:00"),
            entry("other", "/b", "2026-12-02T00:00:00+00:00"),
        ];
        let page = session_page(entries, Some(Path::new("/a")), 0);
        let ids: Vec<_> = page["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["new", "old"]);
        assert_eq!(page["sessions"][0]["cwd"], "/a");
        assert_eq!(page["sessions"][0]["title"], "title new");
        assert!(page["nextCursor"].is_null());
    }

    #[test]
    fn session_pages_continue_with_a_cursor() {
        let entries: Vec<_> = (0..LIST_PAGE + 5)
            .map(|i| {
                entry(
                    &format!("s{i:03}"),
                    "/a",
                    &format!("2026-12-01T00:{:02}:{:02}+00:00", i / 60, i % 60),
                )
            })
            .collect();
        let first = session_page(entries, None, 0);
        assert_eq!(first["sessions"].as_array().unwrap().len(), LIST_PAGE);
        assert_eq!(first["nextCursor"], LIST_PAGE.to_string());
        let entries: Vec<_> = (0..LIST_PAGE + 5)
            .map(|i| {
                entry(
                    &format!("s{i:03}"),
                    "/a",
                    &format!("2026-12-01T00:{:02}:{:02}+00:00", i / 60, i % 60),
                )
            })
            .collect();
        let rest = session_page(entries, None, LIST_PAGE);
        assert_eq!(rest["sessions"].as_array().unwrap().len(), 5);
        assert_eq!(rest["sessions"][4]["sessionId"], "s000");
        assert!(rest["nextCursor"].is_null());
    }

    #[test]
    fn history_replays_turns_with_tools_in_order() {
        let messages = json!([
            {"id":"u1","role":"user","content":"run it","is_compact_boundary":false},
            {"id":"a1","role":"assistant","content":"Done.","thinking":"plan",
             "tool_calls":[
                {"id":"bash-1","name":"Bash","input":{"command":"echo hi"},"result":"{\"exit_code\":0,\"stdout\":\"hi\\n\",\"stderr\":\"\"}","status":"done"},
                {"id":"w-1","name":"Write","input":{"file_path":"a"},"result":null,"status":"running"}
             ]},
            {"id":"c1","role":"user","content":"summary","is_compact_boundary":true},
            {"id":"u2","role":"user","content":[{"type":"text","text":"again"},{"type":"image"}]}
        ]);
        let updates = history_updates(messages.as_array().unwrap());
        let kinds: Vec<_> = updates
            .iter()
            .map(|u| u["sessionUpdate"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "user_message_chunk",
                "agent_thought_chunk",
                "tool_call",
                "tool_call_update",
                "tool_call",
                "tool_call_update",
                "agent_message_chunk",
                "user_message_chunk"
            ]
        );
        assert_eq!(updates[0]["content"]["text"], "run it");
        assert_eq!(updates[2]["toolCallId"], "bash-1");
        assert_eq!(updates[2]["title"], "Bash: echo hi");
        assert_eq!(updates[3]["status"], "completed");
        assert_eq!(updates[3]["content"][0]["content"]["text"], "hi\n");
        assert_eq!(updates[5]["status"], "failed");
        assert_eq!(updates[6]["content"]["text"], "Done.");
        assert_eq!(updates[7]["content"]["text"], "again");
    }
}
