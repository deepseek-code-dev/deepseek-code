//! The Codex app-server protocol over one or more pairs of asynchronous streams.
//!
//! Clients written for `codex app-server` (for example ds-harness-remote's
//! CodeX backend) can drive dcl by pointing their codex command at `dcl`.
//! Messages are JSON-RPC lines without the `jsonrpc` field, as in Codex.
//!
//! A thread is one session of the supplied [`Engine`]. Turn output becomes
//! Codex items: text is an `agentMessage`,
//! thinking a `reasoning` item, Bash a `commandExecution`, file edits a
//! `fileChange`, MCP tools an `mcpToolCall` and other tools a
//! `dynamicToolCall`. Tool approvals are sent as
//! `item/commandExecution/requestApproval` or `item/fileChange/requestApproval`.
//!
//! Supported requests: `initialize`, `account/read`, `model/list`,
//! `project/list`, `project/create`, `thread/start`, `thread/resume`,
//! `thread/fork`, `thread/list`, `thread/read`, `thread/turns/list`,
//! `thread/name/set`, `thread/archive`, `thread/unarchive`,
//! `thread/unsubscribe`, `thread/settings/update`, `thread/goal/get`,
//! `thread/goal/set`, `thread/goal/clear`, `turn/start`, `turn/steer` and
//! `turn/interrupt`, `thread/loaded/list`, `thread/metadata/update`,
//! `thread/compact/start`, and the `thread/queue/*` operations.
//!
//! Setting a goal on an idle thread starts a turn on it. After each completed
//! turn the engine checks an active goal, and a goal not met yet starts the
//! next turn by itself.
use anyhow::Result;
pub use deepseek_code_app_server_protocol as protocol;
pub use deepseek_code_headless as headless;
use headless::{
    answer_parts, content_text, shell_result, AnswerPart, Control, Conversation, Engine, Goal,
    GoalStatus, GoalTurn, GoalUpdate, Models, Stop, TurnEvent, Verdict,
};
use protocol::{
    method, Notification, Request, Response, INTERNAL_ERROR, INVALID_REQUEST, METHOD_NOT_FOUND,
    PARSE_ERROR, VERSION,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicI64, Ordering},
        Arc, Mutex,
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader},
    sync::{mpsc, oneshot},
};

mod connections;
mod queue;
pub use connections::SharedServer;

/// Reasoning efforts a turn may pick, by Codex name; `none` turns thinking off.
/// Listed for a model whose own efforts are unknown.
const EFFORTS: [&str; 6] = ["none", "low", "medium", "high", "xhigh", "max"];
/// The engine's word for leaving the effort to the model.
const DEFAULT_EFFORT: &str = "default";
/// Permission modes a client may pick, with a name and what each one does.
const PERMISSION_MODES: [(&str, &str, &str); 6] = [
    ("ask", "Ask", "Asks before tools that need permission"),
    (
        "accept-edits",
        "Accept edits",
        "Changes files in the project without asking",
    ),
    (
        "plan",
        "Plan",
        "Reads and plans, and changes nothing until the plan is approved",
    ),
    (
        "auto",
        "Auto",
        "Runs routine work and asks about risky calls",
    ),
    (
        "dont-ask",
        "Don't ask",
        "Refuses whatever would need permission",
    ),
    ("bypass", "Bypass", "Runs tools without asking"),
];
/// The most text a saved reasoning or tool output item replays. A long turn
/// can store hundreds of kilobytes of thinking, which remote clients relay to
/// a phone in one history page; the full text stays in the session.
const HISTORY_TEXT_LIMIT: usize = 8 * 1024;
/// UTF-16 units in a goal, the limit of the session store.
const GOAL_LIMIT: usize = 4000;

type RpcResult = Result<Value, (i64, String)>;

/// Host settings and attachment policy. Embedded hosts do not implicitly
/// grant clients read access to local files.
pub struct Options {
    pub home: PathBuf,
    pub permission_mode: Option<String>,
    /// Turn a permitted file into an SDK `image_url` block.
    pub local_image: fn(&Path) -> Result<Value>,
    /// Validate the complete array of text and image blocks before dispatch.
    pub normalize_images: fn(&Value) -> Result<Value>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            home: PathBuf::new(),
            permission_mode: None,
            local_image: |_| anyhow::bail!("Local images are not enabled"),
            normalize_images: |content| Ok(content.clone()),
        }
    }
}

struct Thread<S> {
    id: String,
    instance: Option<String>,
    cwd: PathBuf,
    created_at: i64,
    /// The model reported when the client chose none: the saved model of a
    /// resumed thread, otherwise dcl's configured default.
    default_model: Option<String>,
    /// The effort reported when the client chose none, found the same way.
    default_effort: Option<String>,
    /// Serialize client settings while the worker acknowledges a live mode change.
    settings: tokio::sync::Mutex<()>,
    state: Mutex<ThreadState>,
    worker: S,
}

struct ThreadState {
    /// Chosen by the client and passed as `-m`.
    model: Option<String>,
    /// dcl effort name passed as `--effort`.
    effort: Option<String>,
    /// Codex `AskForApproval` and `SandboxPolicy` values, kept as sent.
    approval: Value,
    sandbox: Value,
    /// The mode chosen by `permissionMode`, or by an approved plan. Otherwise
    /// the approval policy decides.
    permission_mode: Option<&'static str>,
    /// The dcl sandbox mode for `--sandbox`, only once the client chose one:
    /// the default leaves the child's own settings in charge.
    sandbox_mode: Option<&'static str>,
    name: Option<String>,
    /// A name set before the first turn saved the session.
    name_pending: bool,
    git_info: Value,
    queue: queue::Queue,
    active: Option<Active>,
    /// Approvals the client has not answered yet.
    waiting: usize,
    /// Cleared by `thread/unsubscribe`. The thread then reads as not loaded,
    /// but keeps its settings and its child until the engine's idle limit, so
    /// leaving a session neither resets it nor stops its background work.
    subscribed: bool,
    /// The goal of a turn that just started, until the engine has stored it.
    starting_goal: Option<Goal>,
    /// The client was told about a goal, so it also hears when there is none.
    goal_announced: bool,
    /// A goal check between two turns; dropping this gives it up.
    checking: Option<oneshot::Sender<()>>,
}

impl<S> Thread<S> {
    /// The Codex name of the effort turns use, if known.
    fn effort(&self, state: &ThreadState) -> Option<String> {
        let effort = state.effort.as_deref().or(self.default_effort.as_deref());
        effort.filter(|e| *e != DEFAULT_EFFORT).map(codex_effort)
    }
}

impl ThreadState {
    /// The policy reported with a mode is one that is no looser, because
    /// clients send it back with later requests.
    fn set_permission_mode(&mut self, mode: &'static str) {
        self.permission_mode = Some(mode);
        self.approval = json!(match mode {
            "auto" => "on-request",
            "bypass" => "never",
            _ => "untrusted",
        });
    }
}

struct Active {
    turn_id: String,
    started_at: i64,
    control: mpsc::UnboundedSender<Control>,
    interrupting: bool,
}

impl Active {
    fn interrupt(&mut self) {
        self.interrupting = true;
        let _ = self.control.send(Control::Cancel);
    }
}

struct Runtime<E: Engine> {
    engine: Arc<E>,
    options: Options,
    threads: Mutex<HashMap<String, Arc<Thread<E::Session>>>>,
    routes: Mutex<connections::Routes>,
    next_id: AtomicI64,
    disconnected: AtomicBool,
}

struct Server<E: Engine> {
    runtime: Arc<Runtime<E>>,
    connection: i64,
    // Only the original stdio transport drains output after EOF.
    out: Option<mpsc::UnboundedSender<Value>>,
}

impl<E: Engine> std::ops::Deref for Server<E> {
    type Target = Runtime<E>;

    fn deref(&self) -> &Self::Target {
        &self.runtime
    }
}

/// A turn accepted by `turn/start`, started once its response is sent.
struct NewTurn<S> {
    thread: Arc<Thread<S>>,
    turn_id: String,
    started_at: i64,
    content: Value,
    input: Value,
    client_user_message_id: Option<String>,
    claim: Option<queue::Delivery>,
    control: mpsc::UnboundedReceiver<Control>,
    goal: Option<GoalTurn>,
}

/// Serve one connection until EOF. The streams may be borrowed or pinned.
pub async fn serve<E: Engine>(
    engine: E,
    options: Options,
    input: impl AsyncRead,
    output: impl AsyncWrite,
) -> Result<()> {
    let (out, rx) = mpsc::unbounded_channel();
    let server = Arc::new(Server {
        runtime: SharedServer::new(engine, options).runtime,
        connection: 0,
        out: Some(out),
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
            server.send(json!(Response::<Value>::new(
                Value::Null,
                Err((PARSE_ERROR, "Parse error".into()))
            )));
            continue;
        };
        if message["method"].is_string() {
            // Notifications such as `initialized` have no id and get no response.
            if let Ok(request) = serde_json::from_value::<Request>(message) {
                let server = server.clone();
                tokio::spawn(async move { server.dispatch(request).await });
            }
        } else if let Some(id) = message["id"].as_i64() {
            server
                .routes
                .lock()
                .unwrap()
                .answer(server.connection, id, message);
        }
    };
    if server.out.is_none() {
        return result;
    }
    // The client disconnected: interrupt running turns; the writer ends after
    // they have reported their completion.
    server.disconnected.store(true, Ordering::Release);
    server.routes.lock().unwrap().pending.clear();
    for thread in server.threads.lock().unwrap().values() {
        if let Some(active) = &mut thread.state.lock().unwrap().active {
            active.interrupt();
        }
    }
    result
}

fn invalid(message: impl Into<String>) -> (i64, String) {
    (INVALID_REQUEST, message.into())
}

fn internal(error: impl std::fmt::Display) -> (i64, String) {
    (INTERNAL_ERROR, error.to_string())
}

fn notification(method: &str, params: Value) -> Value {
    json!(Notification {
        method: method.to_owned(),
        params: Some(params)
    })
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn secs(rfc3339: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .map(|t| t.timestamp())
        .unwrap_or(0)
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

fn thread_id(params: &Value) -> Result<String, (i64, String)> {
    params["threadId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| invalid("threadId is required"))
}

impl<E: Engine> Server<E> {
    fn notify(&self, method: &str, params: Value) {
        self.send(notification(method, params));
    }

    async fn dispatch(self: Arc<Self>, request: Request) {
        let Request { id, method, params } = request;
        let respond = |result: RpcResult| json!(Response::new(id, result));
        if method.starts_with("thread/queue/") {
            match self.queue(&method, &params).await {
                Ok((response, turn)) => {
                    self.send(respond(Ok(response)));
                    if let Some(turn) = turn {
                        self.run_turn(turn).await;
                    }
                }
                Err(error) => self.send(respond(Err(error))),
            }
            return;
        }
        if method == method::TURN_START || method == method::THREAD_COMPACT_START {
            let compact = method == method::THREAD_COMPACT_START;
            let mut params = params;
            if compact && params.is_object() {
                params["input"] = json!([{"type":"text", "text":"/compact"}]);
            }
            match self.accept_turn(&params).await {
                Ok((response, turn)) => {
                    self.send(respond(Ok(if compact { json!({}) } else { response })));
                    self.run_turn(turn).await;
                }
                Err(error) => self.send(respond(Err(error))),
            }
            return;
        }
        if method == method::THREAD_GOAL_SET {
            match self.goal_set(&params).await {
                Ok((thread, goal, turn)) => {
                    let goal = goal_json(&thread.id, &goal);
                    self.send(respond(Ok(json!({"goal": goal}))));
                    thread.state.lock().unwrap().goal_announced = true;
                    self.notify(
                        method::THREAD_GOAL_UPDATED,
                        json!({"threadId": thread.id, "turnId": null, "goal": goal}),
                    );
                    if let Some(turn) = turn {
                        self.run_turn(turn).await;
                    }
                }
                Err(error) => self.send(respond(Err(error))),
            }
            return;
        }
        if method == method::THREAD_UNSUBSCRIBE {
            let closed = match thread_id(&params) {
                Ok(id) => {
                    let (status, closed) = self.unsubscribe(&id);
                    self.send(respond(Ok(json!({"status": status}))));
                    closed.then_some(id)
                }
                Err(error) => {
                    self.send(respond(Err(error)));
                    None
                }
            };
            if let Some(id) = closed {
                self.notify_closed(&id);
            }
            return;
        }
        let result = match method.as_str() {
            method::INITIALIZE => Ok(self.initialize()),
            method::ACCOUNT_READ => {
                Ok(json!({"account": null, "userId": null, "requiresOpenaiAuth": false}))
            }
            method::MODEL_LIST => Ok(self.model_list().await),
            method::PERMISSION_MODE_LIST => Ok(self.permission_mode_list()),
            method::PROJECT_LIST => self.project_list().await,
            method::PROJECT_CREATE => self.project_create(&params).await,
            method::THREAD_START => self.thread_start(&params).await,
            method::THREAD_RESUME => self.thread_resume(&params).await,
            method::THREAD_FORK => self.thread_fork(&params).await,
            method::THREAD_LIST => self.thread_list(&params).await,
            method::THREAD_LOADED_LIST => self.loaded_list(&params),
            method::THREAD_METADATA_UPDATE => self.metadata_update(&params).await,
            method::THREAD_READ => self.thread_read(&params).await,
            method::THREAD_TURNS_LIST => self.thread_turns_list(&params).await,
            method::THREAD_NAME_SET => self.thread_name_set(&params).await,
            method::THREAD_ARCHIVE => self.thread_archive(&params, true).await,
            method::THREAD_UNARCHIVE => self.thread_archive(&params, false).await,
            method::THREAD_SETTINGS_UPDATE => self.thread_settings_update(&params).await,
            method::THREAD_GOAL_GET => self.goal_get(&params).await,
            method::THREAD_GOAL_CLEAR => self.goal_clear(&params).await,
            method::TURN_STEER => self.turn_steer(&params),
            method::TURN_INTERRUPT => self.turn_interrupt(&params),
            other => Err((METHOD_NOT_FOUND, format!("method not found: {other}"))),
        };
        let resume = method == method::THREAD_RESUME && result.is_ok();
        self.send(respond(result));
        if resume {
            if let Some(thread) = params["threadId"].as_str().and_then(|id| self.loaded(id)) {
                if let Some(turn) = self.resume_queued_turn(&thread) {
                    self.run_turn(turn).await;
                }
            }
        }
    }

    fn initialize(&self) -> Value {
        json!({
            "userAgent": format!("deepseek-code/{VERSION}"),
            "codexHome": self.options.home,
            "platformFamily": if cfg!(windows) { "windows" } else { "unix" },
            "platformOs": std::env::consts::OS,
        })
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&E) -> Result<T> + Send + 'static,
    ) -> Result<T, (i64, String)> {
        headless::blocking(&self.engine, work)
            .await
            .map_err(|error| internal(format!("{error:#}")))
    }

    async fn model_list(&self) -> Value {
        let models = self
            .blocking(|engine| Ok(engine.models()))
            .await
            .unwrap_or_default();
        json!({"data": model_entries(&models), "nextCursor": null})
    }

    /// The modes a thread may use: all, or the one fixed by the host.
    fn permission_mode_list(&self) -> Value {
        let fixed = self.options.permission_mode.as_deref();
        let default = fixed.unwrap_or("auto");
        let data: Vec<Value> = PERMISSION_MODES
            .iter()
            .filter(|(id, ..)| fixed.is_none_or(|fixed| fixed == *id))
            .map(|(id, name, description)| {
                json!({"id": id, "displayName": name, "description": description, "isDefault": *id == default})
            })
            .collect();
        json!({"data": data, "nextCursor": null})
    }

    /// Refuses a `permissionMode` that would not take effect.
    fn check_permission_mode(&self, params: &Value) -> Result<(), (i64, String)> {
        let value = &params["permissionMode"];
        if value.is_null() {
            return Ok(());
        }
        let mode = value
            .as_str()
            .and_then(known_mode)
            .ok_or_else(|| invalid(format!("unknown permissionMode: {value}")))?;
        match self.options.permission_mode.as_deref() {
            Some(fixed) if fixed != mode => Err(invalid(format!(
                "the server was started with permission mode {fixed}"
            ))),
            _ => Ok(()),
        }
    }

    fn effective_mode(&self, state: &ThreadState) -> String {
        self.options.permission_mode.clone().unwrap_or_else(|| {
            state
                .permission_mode
                .unwrap_or_else(|| permission_mode(&state.approval, &state.sandbox))
                .to_owned()
        })
    }

    /// dcl projects with folders, plus one per session directory outside them,
    /// so every saved thread lies under a listed root.
    async fn project_list(&self) -> RpcResult {
        let (projects, sessions) = self
            .blocking(|engine| Ok((engine.projects()?, engine.sessions()?)))
            .await?;
        let mut data: Vec<Value> = Vec::new();
        let mut roots: Vec<PathBuf> = Vec::new();
        for project in projects {
            let folders: Vec<PathBuf> = project
                .folders
                .into_iter()
                .filter(|p| p.is_absolute())
                .collect();
            if folders.is_empty() {
                continue;
            }
            data.push(project_json(
                &project.id,
                &project.name,
                &folders,
                secs(&project.created_at),
                secs(&project.updated_at),
                data.len(),
            ));
            roots.extend(folders.iter().map(|p| canonical(p)));
        }
        let mut seen = HashSet::new();
        for row in sessions.iter().filter(|row| !row.archived) {
            let Some(cwd) = row
                .workspace_path
                .as_deref()
                .map(Path::new)
                .filter(|p| p.is_absolute())
            else {
                continue;
            };
            let cwd = canonical(cwd);
            if roots.iter().any(|root| cwd.starts_with(root)) || !seen.insert(cwd.clone()) {
                continue;
            }
            let name = cwd
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| cwd.display().to_string());
            let updated = secs(&row.updated_at);
            data.push(project_json(
                &format!("cwd:{}", cwd.display()),
                &name,
                &[cwd],
                updated,
                updated,
                data.len(),
            ));
        }
        Ok(json!({"data": data, "nextCursor": null}))
    }

    async fn project_create(&self, params: &Value) -> RpcResult {
        let name = params["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| invalid("name is required"))?
            .to_owned();
        let root = params["roots"][0]["path"]
            .as_str()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
            .ok_or_else(|| invalid("roots must name one existing absolute directory"))?;
        let root = canonical(&root);
        let project = self
            .blocking(move |engine| engine.create_project(name, root))
            .await?;
        Ok(
            json!({"project": project_json(&project.id, &project.name, &project.folders, secs(&project.created_at), secs(&project.updated_at), 0)}),
        )
    }

    fn loaded(&self, id: &str) -> Option<Arc<Thread<E::Session>>> {
        self.threads.lock().unwrap().get(id).cloned()
    }

    fn register(&self, thread: Thread<E::Session>) -> Arc<Thread<E::Session>> {
        let thread = Arc::new(thread);
        self.subscribe(&thread.id);
        self.threads
            .lock()
            .unwrap()
            .insert(thread.id.clone(), thread.clone());
        thread
    }

    /// Default approval settings for a new thread.
    fn default_permissions(&self) -> (Value, &'static str) {
        if self.options.permission_mode.as_deref() == Some("bypass") {
            (json!("never"), "danger-full-access")
        } else {
            (json!("on-request"), "workspace-write")
        }
    }

    /// The saved default, read only for a client that goes back to it.
    async fn default_effort(&self, params: &Value) -> Result<Option<String>, (i64, String)> {
        match effort_param(params) {
            Some(effort) if dcl_effort(effort).is_none() => {
                self.blocking(|engine| Ok(engine.models().default_effort))
                    .await
            }
            _ => Ok(None),
        }
    }

    fn new_state(
        &self,
        cwd: &Path,
        params: &Value,
        name: Option<String>,
        default_effort: Option<&str>,
    ) -> ThreadState {
        let (approval, sandbox) = self.default_permissions();
        let mut state = ThreadState {
            model: None,
            effort: None,
            approval,
            sandbox: sandbox_policy(&json!(sandbox), cwd),
            permission_mode: None,
            sandbox_mode: None,
            name,
            name_pending: false,
            git_info: Value::Null,
            queue: Default::default(),
            active: None,
            waiting: 0,
            subscribed: true,
            starting_goal: None,
            goal_announced: false,
            checking: None,
        };
        apply_settings(&mut state, params, cwd, default_effort);
        state
    }

    async fn thread_start(&self, params: &Value) -> RpcResult {
        let cwd = match params["cwd"].as_str() {
            Some(cwd) => PathBuf::from(cwd),
            None => std::env::current_dir().map_err(internal)?,
        };
        if !cwd.is_absolute() || !cwd.is_dir() {
            return Err(invalid("cwd must be an existing absolute directory"));
        }
        self.check_permission_mode(params)?;
        let id = uuid::Uuid::new_v4().to_string();
        let (target, directory) = (id.clone(), cwd.clone());
        let (instance, models) = self
            .blocking(move |engine| {
                Ok((engine.create_thread(&target, &directory)?, engine.models()))
            })
            .await?;
        let state = self.new_state(&cwd, params, None, models.default_effort.as_deref());
        let thread = self.register(Thread {
            id,
            instance,
            cwd,
            created_at: now_secs(),
            default_model: models.default,
            default_effort: models.default_effort,
            settings: Default::default(),
            state: Mutex::new(state),
            worker: Default::default(),
        });
        let response = self.thread_response(&thread, Vec::new(), None).await;
        self.notify(
            method::THREAD_STARTED,
            json!({"thread": response["thread"]}),
        );
        Ok(response)
    }

    /// The saved session with its messages, if it exists.
    async fn saved(&self, id: &str) -> Result<Option<(Conversation, Vec<Value>)>, (i64, String)> {
        let target = id.to_owned();
        let saved = self.blocking(move |engine| engine.history(&target)).await?;
        if let Some(thread) = self.loaded(id).filter(|t| t.instance.is_some()) {
            if saved.as_ref().and_then(|(row, _)| row.instance.as_ref()) != thread.instance.as_ref()
            {
                return Err(invalid(format!("thread deleted or replaced: {id}")));
            }
        }
        Ok(saved)
    }

    async fn check_instance(&self, thread: &Thread<E::Session>) -> Result<(), (i64, String)> {
        if let Some(instance) = &thread.instance {
            let id = thread.id.clone();
            let current = self
                .blocking(move |engine| engine.thread_instance(&id))
                .await?;
            if current.as_ref() != Some(instance) {
                return Err(invalid("thread deleted or replaced"));
            }
        }
        Ok(())
    }

    async fn git_info(&self, id: &str) -> RpcResult {
        let id = id.to_owned();
        self.blocking(move |engine| {
            Ok(engine
                .thread_metadata(&id)?
                .map(|(_, git)| git)
                .unwrap_or_default())
        })
        .await
    }

    fn loaded_list(&self, params: &Value) -> RpcResult {
        let (offset, limit) = page(params)?;
        let mut ids: Vec<_> = self
            .threads
            .lock()
            .unwrap()
            .values()
            .filter_map(|thread| {
                let state = thread.state.lock().unwrap();
                (state.subscribed || state.active.is_some()).then(|| thread.id.clone())
            })
            .collect();
        ids.sort_unstable();
        let end = offset.saturating_add(limit).min(ids.len());
        Ok(
            json!({"data": ids.get(offset..end).unwrap_or_default(), "nextCursor": (end < ids.len()).then(|| end.to_string())}),
        )
    }

    async fn metadata_update(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let patch = params["gitInfo"]
            .as_object()
            .ok_or_else(|| invalid("gitInfo is required"))?
            .clone();
        for (key, value) in &patch {
            if !matches!(key.as_str(), "sha" | "branch" | "originUrl")
                || !(value.is_null() || value.as_str().is_some_and(|s| !s.trim().is_empty()))
            {
                return Err(invalid(format!("invalid gitInfo.{key}")));
            }
        }
        let (thread, _) = self.thread_or_load(&id, &Value::Null, false).await?;
        let target = thread.clone();
        self.blocking(move |engine| {
            let mut state = target.state.lock().unwrap();
            let mut git = state.git_info.clone();
            if git.is_null() {
                git = json!({"sha":null,"branch":null,"originUrl":null});
            }
            for (key, value) in patch {
                git[key] = value;
            }
            engine.save_thread_metadata(&id, target.instance.as_deref(), &git)?;
            state.git_info = git;
            Ok(())
        })
        .await?;
        Ok(json!({"thread": self.thread_value(&thread, Vec::new(), None)}))
    }

    /// An active child owns the policy. Do not publish a mode it rejected, or
    /// hold the state lock while waiting for its answer (interrupt must work).
    async fn apply_loaded_settings(
        &self,
        thread: &Thread<E::Session>,
        params: &Value,
        default_effort: Option<&str>,
        starting_turn: bool,
    ) -> Result<(), (i64, String)> {
        let _guard = thread.settings.lock().await;
        let (turn_id, ack) = {
            let mut state = thread.state.lock().unwrap();
            let apply = |state: &mut ThreadState| {
                apply_settings(state, params, &thread.cwd, default_effort);
                state.subscribed = true;
            };
            let Some(active) = &state.active else {
                apply(&mut state);
                return Ok(());
            };
            if starting_turn {
                return Err(invalid("thread already has an active turn"));
            }
            for key in ["sandboxPolicy", "sandbox"] {
                if !params[key].is_null()
                    && sandbox_mode(&sandbox_policy(&params[key], &thread.cwd))
                        != state.sandbox_mode
                {
                    return Err(invalid("cannot change the sandbox during an active turn"));
                }
            }
            let mode = params["permissionMode"]
                .as_str()
                .and_then(known_mode)
                .or_else(|| {
                    (!params["approvalPolicy"].is_null())
                        .then(|| permission_mode(&params["approvalPolicy"], &state.sandbox))
                });
            let Some(mode) = mode.filter(|mode| {
                self.options.permission_mode.is_none() && *mode != self.effective_mode(&state)
            }) else {
                apply(&mut state);
                return Ok(());
            };
            let (reply, ack) = oneshot::channel();
            active
                .control
                .send(Control::SetPermissionMode {
                    mode: mode.into(),
                    reply,
                })
                .map_err(|_| invalid("turn ended before permission mode change"))?;
            (active.turn_id.clone(), ack)
        };
        ack.await
            .map_err(|_| invalid("turn ended before permission mode confirmation"))?
            .map_err(internal)?;
        let mut state = thread.state.lock().unwrap();
        if state
            .active
            .as_ref()
            .is_some_and(|active| active.turn_id != turn_id)
        {
            return Err(invalid("turn changed before permission mode confirmation"));
        }
        apply_settings(&mut state, params, &thread.cwd, default_effort);
        state.subscribed = true;
        Ok(())
    }

    /// A loaded thread, or the saved session loaded with `params` applied.
    async fn thread_or_load(
        &self,
        id: &str,
        params: &Value,
        starting_turn: bool,
    ) -> Result<(Arc<Thread<E::Session>>, Option<Vec<Value>>), (i64, String)> {
        self.check_permission_mode(params)?;
        let default_effort = self.default_effort(params).await?;
        if let Some(thread) = self.loaded(id) {
            self.check_instance(&thread).await?;
            self.apply_loaded_settings(&thread, params, default_effort.as_deref(), starting_turn)
                .await?;
            self.subscribe(id);
            return Ok((thread, None));
        }
        let (row, messages) = self
            .saved(id)
            .await?
            .ok_or_else(|| invalid(format!("no rollout found for thread id {id}")))?;
        let cwd = params["cwd"]
            .as_str()
            .or(row.workspace_path.as_deref())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| invalid("the thread has no working directory"))?;
        let saved_model = row.model;
        let name = row.title.filter(|t| !t.trim().is_empty());
        let mut state = self.new_state(&cwd, params, name, default_effort.as_deref());
        state.git_info = self.git_info(id).await?;
        // Another request may have loaded it meanwhile; keep that one.
        let mut threads = self.threads.lock().unwrap();
        let thread = threads
            .entry(id.to_owned())
            .or_insert_with(|| {
                Arc::new(Thread {
                    id: id.to_owned(),
                    instance: row.instance,
                    cwd,
                    created_at: secs(&row.created_at),
                    default_model: saved_model,
                    default_effort: row.effort,
                    settings: Default::default(),
                    state: Mutex::new(state),
                    worker: Default::default(),
                })
            })
            .clone();
        drop(threads);
        self.subscribe(id);
        Ok((thread, Some(messages)))
    }

    async fn thread_resume(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let (thread, messages) = self.thread_or_load(&id, params, false).await?;
        let turns = if params["excludeTurns"].as_bool().unwrap_or(false) {
            Vec::new()
        } else {
            let messages = match messages {
                Some(messages) => messages,
                None => self
                    .saved(&id)
                    .await?
                    .map(|(_, messages)| messages)
                    .unwrap_or_default(),
            };
            self.turns(&thread, &messages)
        };
        let mut response = self.thread_response(&thread, turns, None).await;
        response["collaborationMode"] = Value::Null;
        response["turnsBackwardsCursor"] = Value::Null;
        response["itemsBackwardsCursor"] = Value::Null;
        Ok(response)
    }

    async fn thread_fork(&self, params: &Value) -> RpcResult {
        if !params["beforeTurnId"].is_null() || !params["lastTurnId"].is_null() {
            return Err(invalid("only whole-thread forks are supported"));
        }
        let source = thread_id(params)?;
        self.check_permission_mode(params)?;
        let default_effort = self.default_effort(params).await?;
        let (row, _) = self
            .saved(&source)
            .await?
            .ok_or_else(|| invalid(format!("no rollout found for thread id {source}")))?;
        let from = source.clone();
        let (id, instance) = self
            .blocking(move |engine| {
                let id = engine.fork(&from)?;
                let instance = engine.thread_instance(&id)?;
                Ok((id, instance))
            })
            .await?;
        let cwd = params["cwd"]
            .as_str()
            .or(row.workspace_path.as_deref())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| invalid("the thread has no working directory"))?;
        let saved_model = row.model;
        let name = row.title.filter(|t| !t.trim().is_empty());
        let state = self.new_state(&cwd, params, name, default_effort.as_deref());
        let thread = self.register(Thread {
            id: id.clone(),
            instance,
            cwd,
            created_at: now_secs(),
            default_model: saved_model,
            default_effort: row.effort,
            settings: Default::default(),
            state: Mutex::new(state),
            worker: Default::default(),
        });
        let turns = if params["excludeTurns"].as_bool().unwrap_or(false) {
            Vec::new()
        } else {
            self.saved(&id)
                .await?
                .map(|(_, messages)| self.turns(&thread, &messages))
                .unwrap_or_default()
        };
        let response = self.thread_response(&thread, turns, Some(&source)).await;
        self.notify(
            method::THREAD_STARTED,
            json!({"thread": response["thread"]}),
        );
        Ok(response)
    }

    /// The unsubscribe status, and whether the thread closed at once. One with
    /// a running turn closes when the turn ends.
    fn unsubscribe(&self, id: &str) -> (&'static str, bool) {
        let Some(thread) = self.loaded(id) else {
            return ("notLoaded", false);
        };
        if self.out.is_none() {
            return self.routes.lock().unwrap().unsubscribe(self.connection, id);
        }
        let mut state = thread.state.lock().unwrap();
        let idle = state.active.is_none();
        match (std::mem::take(&mut state.subscribed), idle) {
            (true, _) => ("unsubscribed", idle),
            (false, true) => ("notLoaded", false),
            (false, false) => ("notSubscribed", false),
        }
    }

    /// Clients that unsubscribed wait for `thread/closed` before they use the
    /// thread again.
    fn notify_closed(&self, id: &str) {
        if self.out.is_none() {
            self.reply(notification(method::THREAD_CLOSED, json!({"threadId": id})));
            return;
        }
        self.notify(
            method::THREAD_STATUS_CHANGED,
            json!({"threadId": id, "status": {"type": "notLoaded"}}),
        );
        self.notify(method::THREAD_CLOSED, json!({"threadId": id}));
    }

    fn status(&self, id: &str) -> Value {
        let Some(thread) = self.loaded(id) else {
            return json!({"type": "notLoaded"});
        };
        let state = thread.state.lock().unwrap();
        status_value(&state)
    }

    async fn thread_list(&self, params: &Value) -> RpcResult {
        // The session store doesn't assign parentage to independent conversations.
        // Never expose unrelated sessions as descendants of this thread.
        if params["ancestorThreadId"].is_string() {
            return Ok(json!({"data": [], "nextCursor": null, "backwardsCursor": null}));
        }
        let rows = self.blocking(Engine::sessions).await?;
        let archived = params["archived"].as_bool().unwrap_or(false);
        let cwds: Option<Vec<PathBuf>> = match &params["cwd"] {
            Value::String(cwd) => Some(vec![canonical(Path::new(cwd))]),
            Value::Array(cwds) => Some(
                cwds.iter()
                    .filter_map(Value::as_str)
                    .map(|cwd| canonical(Path::new(cwd)))
                    .collect(),
            ),
            _ => None,
        };
        let search = params["searchTerm"]
            .as_str()
            .map(str::to_lowercase)
            .filter(|s| !s.is_empty());
        let mut rows: Vec<Conversation> = rows
            .into_iter()
            .filter(|row| row.archived == archived)
            .filter(|row| {
                row.workspace_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p).is_absolute())
            })
            .filter(|row| {
                cwds.as_ref().is_none_or(|cwds| {
                    let cwd =
                        canonical(Path::new(row.workspace_path.as_deref().unwrap_or_default()));
                    cwds.contains(&cwd)
                })
            })
            .filter(|row| {
                search.as_ref().is_none_or(|search| {
                    row.title
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(search)
                })
            })
            .collect();
        let by_created = params["sortKey"] == "created_at";
        let key = |row: &Conversation| {
            secs(if by_created {
                &row.created_at
            } else {
                &row.updated_at
            })
        };
        rows.sort_by(|a, b| key(b).cmp(&key(a)).then_with(|| a.id.cmp(&b.id)));
        if params["sortDirection"] == "asc" {
            rows.reverse();
        }
        let (offset, limit) = page(params)?;
        let total = rows.len();
        let data: Vec<Value> = rows
            .iter()
            .skip(offset)
            .take(limit)
            .map(|row| self.row_thread(row, Vec::new()))
            .collect();
        let next = offset + limit;
        Ok(
            json!({"data": data, "nextCursor": (next < total).then(|| next.to_string()), "backwardsCursor": null}),
        )
    }

    fn row_thread(&self, row: &Conversation, turns: Vec<Value>) -> Value {
        let model = row.model.clone();
        let name = row.title.as_deref().filter(|t| !t.trim().is_empty());
        let loaded = self.loaded(&row.id);
        let (model, effort, name, git_info) = match &loaded {
            Some(thread) => {
                let state = thread.state.lock().unwrap();
                (
                    state.model.clone().or(model),
                    thread.effort(&state),
                    state.name.clone().or(name.map(str::to_owned)),
                    state.git_info.clone(),
                )
            }
            None => (
                model,
                row.effort.as_deref().map(codex_effort),
                name.map(str::to_owned),
                Value::Null,
            ),
        };
        thread_json(&ThreadView {
            id: &row.id,
            git_info: &git_info,
            cwd: Path::new(row.workspace_path.as_deref().unwrap_or_default()),
            name: name.as_deref(),
            model: model.as_deref(),
            effort,
            created_at: secs(&row.created_at),
            updated_at: secs(&row.updated_at),
            status: self.status(&row.id),
            forked_from: None,
            turns,
        })
    }

    async fn thread_read(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let include = params["includeTurns"].as_bool().unwrap_or(false);
        match self.saved(&id).await? {
            Some((row, messages)) => {
                let turns = match (include, self.loaded(&id)) {
                    (false, _) => Vec::new(),
                    (true, Some(thread)) => self.turns(&thread, &messages),
                    (true, None) => history_turns(&messages),
                };
                let mut value = self.row_thread(&row, turns);
                if self.loaded(&id).is_none() {
                    value["gitInfo"] = self.git_info(&id).await?;
                }
                Ok(json!({"thread": value}))
            }
            // Started in this process but not saved by a first turn yet.
            None => match self.loaded(&id) {
                Some(thread) => Ok(json!({"thread": self.thread_value(&thread, Vec::new(), None)})),
                None => Err(invalid(format!("thread not found: {id}"))),
            },
        }
    }

    async fn thread_turns_list(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let mut turns = match self.saved(&id).await? {
            Some((_, messages)) => match self.loaded(&id) {
                Some(thread) => self.turns(&thread, &messages),
                None => history_turns(&messages),
            },
            None if self.loaded(&id).is_some() => Vec::new(),
            None => return Err(invalid(format!("thread not found: {id}"))),
        };
        if params["sortDirection"] != "asc" {
            turns.reverse();
        }
        let (offset, limit) = page(params)?;
        let total = turns.len();
        let data: Vec<Value> = turns.into_iter().skip(offset).take(limit).collect();
        let next = offset + limit;
        Ok(
            json!({"data": data, "nextCursor": (next < total).then(|| next.to_string()), "backwardsCursor": null}),
        )
    }

    /// Saved turns; a running turn is reported with its live id and status.
    fn turns(&self, thread: &Thread<E::Session>, messages: &[Value]) -> Vec<Value> {
        let mut turns = history_turns(messages);
        let state = thread.state.lock().unwrap();
        if let Some(active) = &state.active {
            match turns.last_mut() {
                Some(last) if last["id"] == active.turn_id => last["status"] = json!("inProgress"),
                Some(last) if last["status"] == "inProgress" => last["id"] = json!(active.turn_id),
                _ => turns.push(turn_json(
                    &active.turn_id,
                    Vec::new(),
                    "full",
                    "inProgress",
                    None,
                    Some(active.started_at),
                    None,
                )),
            }
        }
        turns
    }

    async fn thread_name_set(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let name = params["name"]
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| invalid("name is required"))?
            .to_owned();
        let saved = headless::saved(&self.engine, &id).await;
        let loaded = self.loaded(&id);
        if !saved && loaded.is_none() {
            return Err(invalid(format!("thread not found: {id}")));
        }
        if let Some(thread) = &loaded {
            self.check_instance(thread).await?;
            let mut state = thread.state.lock().unwrap();
            state.name = Some(name.clone());
            state.name_pending = !saved;
        }
        if saved {
            let (rename, title) = (id.clone(), name.clone());
            self.blocking(move |engine| engine.rename(&rename, &title))
                .await?;
        }
        self.notify(
            method::THREAD_NAME_UPDATED,
            json!({"threadId": id, "threadName": name}),
        );
        Ok(json!({}))
    }

    async fn thread_archive(&self, params: &Value, archived: bool) -> RpcResult {
        let id = thread_id(params)?;
        let target = id.clone();
        if let Some(thread) = self.loaded(&id) {
            self.check_instance(&thread).await?;
        }
        // In-memory engines may not save until the first turn.
        if self.loaded(&id).is_none() || headless::saved(&self.engine, &id).await {
            self.blocking(move |engine| engine.archive(&target, archived))
                .await?;
        }
        self.notify(
            if archived {
                method::THREAD_ARCHIVED
            } else {
                method::THREAD_UNARCHIVED
            },
            json!({"threadId": id}),
        );
        if archived {
            return Ok(json!({}));
        }
        let (row, _) = self
            .saved(&id)
            .await?
            .ok_or_else(|| invalid(format!("thread not found: {id}")))?;
        Ok(json!({"thread": self.row_thread(&row, Vec::new())}))
    }

    async fn add_auto_status(&self, settings: &mut Value) {
        if settings["permissionMode"] == "auto" {
            if let Ok(Some(configured)) = self
                .blocking(|engine| Ok(engine.auto_classifier_configured()))
                .await
            {
                settings["autoClassifierConfigured"] = json!(configured);
            }
        }
    }

    async fn thread_settings_update(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let (thread, _) = self.thread_or_load(&id, params, false).await?;
        let mut settings = {
            let state = thread.state.lock().unwrap();
            json!({
                "approvalPolicy": state.approval,
                "approvalsReviewer": "user",
                "sandboxPolicy": state.sandbox,
                "model": state.model.clone().or_else(|| thread.default_model.clone()).unwrap_or_default(),
                "effort": thread.effort(&state),
                "reasoningEffort": thread.effort(&state),
                "permissionMode": self.effective_mode(&state),
            })
        };
        self.add_auto_status(&mut settings).await;
        self.notify(
            method::THREAD_SETTINGS_UPDATED,
            json!({"threadId": id, "threadSettings": settings}),
        );
        Ok(json!({}))
    }

    fn thread_value(
        &self,
        thread: &Thread<E::Session>,
        turns: Vec<Value>,
        forked_from: Option<&str>,
    ) -> Value {
        let state = thread.state.lock().unwrap();
        let model = state.model.clone().or_else(|| thread.default_model.clone());
        thread_json(&ThreadView {
            id: &thread.id,
            git_info: &state.git_info,
            cwd: &thread.cwd,
            name: state.name.as_deref(),
            model: model.as_deref(),
            effort: thread.effort(&state),
            created_at: thread.created_at,
            updated_at: now_secs(),
            status: status_value(&state),
            forked_from,
            turns,
        })
    }

    /// The fields shared by the start, resume and fork responses.
    async fn thread_response(
        &self,
        thread: &Thread<E::Session>,
        turns: Vec<Value>,
        forked_from: Option<&str>,
    ) -> Value {
        let value = self.thread_value(thread, turns, forked_from);
        let mut response = {
            let state = thread.state.lock().unwrap();
            json!({
                "thread": value,
                "model": state.model.clone().or_else(|| thread.default_model.clone()).unwrap_or_default(),
                "modelProvider": "deepseek-code",
                "serviceTier": null,
                "disabledPluginIds": [],
                "cwd": thread.cwd,
                "instructionSources": [],
                "approvalPolicy": state.approval,
                "approvalsReviewer": "user",
                "sandbox": state.sandbox,
                "reasoningEffort": thread.effort(&state),
                "permissionMode": self.effective_mode(&state),
            })
        };
        self.add_auto_status(&mut response).await;
        response
    }

    async fn accept_turn(
        &self,
        params: &Value,
    ) -> Result<(Value, NewTurn<E::Session>), (i64, String)> {
        let id = thread_id(params)?;
        let input = params["input"].clone();
        let content = sdk_content(&self.options, &input)?;
        if content_text(&content).trim().is_empty() && !content.is_array() {
            return Err(invalid("input must not be empty"));
        }
        let (thread, _) = self.thread_or_load(&id, params, true).await?;
        let mut turn = self
            .begin_turn(&thread, input, content, None)
            .ok_or_else(|| invalid("thread already has an active turn"))?;
        turn.client_user_message_id = params["clientUserMessageId"].as_str().map(str::to_owned);
        let started = turn_json(
            &turn.turn_id,
            Vec::new(),
            "notLoaded",
            "inProgress",
            None,
            Some(turn.started_at),
            None,
        );
        Ok((json!({"turn": started}), turn))
    }

    /// Marks the thread busy with a new turn, unless it already is.
    fn begin_turn(
        &self,
        thread: &Arc<Thread<E::Session>>,
        input: Value,
        content: Value,
        goal: Option<GoalTurn>,
    ) -> Option<NewTurn<E::Session>> {
        let mut state = thread.state.lock().unwrap();
        self.begin_turn_locked(thread, &mut state, input, content, goal, None)
    }

    fn begin_turn_locked(
        &self,
        thread: &Arc<Thread<E::Session>>,
        state: &mut ThreadState,
        input: Value,
        content: Value,
        goal: Option<GoalTurn>,
        claim: Option<queue::Delivery>,
    ) -> Option<NewTurn<E::Session>> {
        let (control_tx, control) = mpsc::unbounded_channel();
        let turn_id = claim
            .as_ref()
            .map(|c| c.id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let started_at = now_secs();
        {
            if state.active.is_some() {
                return None;
            }
            // This turn goes first; the goal is checked after it.
            state.checking = None;
            let mut active = Active {
                turn_id: turn_id.clone(),
                started_at,
                control: control_tx,
                interrupting: false,
            };
            // EOF can precede registration when the last line was buffered.
            if self.disconnected.load(Ordering::Acquire) {
                active.interrupt();
            }
            state.active = Some(active);
        }
        Some(NewTurn {
            thread: thread.clone(),
            turn_id,
            started_at,
            content,
            input,
            client_user_message_id: None,
            claim,
            control,
            goal,
        })
    }

    /// Runs a turn and the ones an unfinished goal asks for after it.
    async fn run_turn(self: &Arc<Self>, mut turn: NewTurn<E::Session>) {
        let thread = turn.thread.clone();
        while self.run_one_turn(turn).await {
            if let Some(next) = self.next_queued_turn(&thread) {
                turn = next;
                continue;
            }
            let Some(step) = self.next_goal_step(&thread).await else {
                return;
            };
            match self.begin_turn(&thread, Value::Null, json!(step), Some(GoalTurn::Step)) {
                Some(next) => turn = next,
                None => return,
            }
        }
    }

    async fn turn_request(
        &self,
        thread: &Thread<E::Session>,
        content: Value,
        goal: Option<GoalTurn>,
    ) -> headless::TurnRequest {
        let (model, effort, mode, sandbox) = {
            let state = thread.state.lock().unwrap();
            let mode = self.effective_mode(&state);
            let sandbox = state.sandbox_mode.map(str::to_owned);
            (state.model.clone(), state.effort.clone(), mode, sandbox)
        };
        headless::TurnRequest {
            cwd: thread.cwd.clone(),
            session_id: thread.id.clone(),
            resume: thread.instance.is_some() || headless::saved(&self.engine, &thread.id).await,
            model,
            effort,
            permission_mode: Some(mode),
            durable_approvals: true,
            sandbox,
            content,
            app_input: None,
            goal,
        }
    }

    /// What the goal asks for after a completed turn. `None` when it is met,
    /// paused or gone, or when the user started a turn meanwhile.
    async fn next_goal_step(&self, thread: &Arc<Thread<E::Session>>) -> Option<String> {
        if !self.goal_is_active(thread).await {
            return None;
        }
        let request = self.turn_request(thread, Value::Null, None).await;
        let (checking, given_up) = oneshot::channel();
        {
            let mut state = thread.state.lock().unwrap();
            if state.active.is_some() || self.disconnected.load(Ordering::Acquire) {
                return None;
            }
            state.checking = Some(checking);
        }
        let next = tokio::select! {
            next = self.engine.next_goal_step(&thread.worker, request) => next,
            _ = given_up => return None,
        };
        if next.is_err() {
            // Nothing works on it any more, so it must not look active.
            let _ = self.change_goal(thread, GoalUpdate::Pause).await;
        }
        self.announce_goal(thread).await;
        // A pause or clear can arrive after the check answered.
        let next = next.ok().flatten()?;
        self.goal_is_active(thread).await.then_some(next)
    }

    async fn read_goal(&self, thread: &Thread<E::Session>) -> Result<Option<Goal>, (i64, String)> {
        let id = thread.id.clone();
        self.blocking(move |engine| engine.goal(&id)).await
    }

    async fn change_goal(
        &self,
        thread: &Thread<E::Session>,
        update: GoalUpdate,
    ) -> Result<(), (i64, String)> {
        let id = thread.id.clone();
        self.blocking(move |engine| engine.update_goal(&id, update))
            .await
    }

    async fn goal_is_active(&self, thread: &Thread<E::Session>) -> bool {
        self.engine.supports_goals()
            && self
                .read_goal(thread)
                .await
                .is_ok_and(|goal| goal.is_some_and(|goal| goal.status == GoalStatus::Active))
    }

    /// Reports the stored goal, or that the one the client knows is gone.
    async fn announce_goal(&self, thread: &Thread<E::Session>) {
        if !self.engine.supports_goals() {
            return;
        }
        let Ok(goal) = self.read_goal(thread).await else {
            return;
        };
        let known = std::mem::replace(
            &mut thread.state.lock().unwrap().goal_announced,
            goal.is_some(),
        );
        match goal {
            Some(goal) => self.notify(
                method::THREAD_GOAL_UPDATED,
                json!({"threadId": thread.id, "turnId": null, "goal": goal_json(&thread.id, &goal)}),
            ),
            None if known => {
                self.notify(method::THREAD_GOAL_CLEARED, json!({"threadId": thread.id}))
            }
            None => {}
        }
    }

    /// The thread of a goal request and its stored goal. The turn that sets a
    /// goal stores it a moment after it started; changes wait for that.
    async fn goal_thread(
        &self,
        params: &Value,
    ) -> Result<(Arc<Thread<E::Session>>, Option<Goal>), (i64, String)> {
        self.goals_supported()?;
        let (thread, _) = self
            .thread_or_load(&thread_id(params)?, &Value::Null, false)
            .await?;
        loop {
            let goal = self.read_goal(&thread).await?;
            {
                let mut state = thread.state.lock().unwrap();
                let stored = state.starting_goal.as_ref().is_none_or(|starting| {
                    goal.as_ref()
                        .is_some_and(|goal| goal.started_ms >= starting.started_ms)
                });
                if stored || state.active.is_none() {
                    state.starting_goal = None;
                    return Ok((thread.clone(), goal));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    fn goals_supported(&self) -> Result<(), (i64, String)> {
        if self.engine.supports_goals() {
            return Ok(());
        }
        Err((METHOD_NOT_FOUND, "goals are not supported".into()))
    }

    async fn goal_get(&self, params: &Value) -> RpcResult {
        self.goals_supported()?;
        let id = thread_id(params)?;
        let starting = self
            .loaded(&id)
            .and_then(|thread| thread.state.lock().unwrap().starting_goal.clone());
        let goal = match starting {
            Some(goal) => Some(goal),
            None => {
                let id = id.clone();
                self.blocking(move |engine| engine.goal(&id)).await?
            }
        };
        Ok(json!({"goal": goal.map(|goal| goal_json(&id, &goal))}))
    }

    async fn goal_clear(&self, params: &Value) -> RpcResult {
        let (thread, goal) = self.goal_thread(params).await?;
        if goal.is_some() {
            self.change_goal(&thread, GoalUpdate::Clear).await?;
            thread.state.lock().unwrap().checking = None;
            self.announce_goal(&thread).await;
        }
        Ok(json!({"cleared": goal.is_some()}))
    }

    /// The thread, its goal after the change, and the turn that works on it
    /// when none is running.
    async fn goal_set(
        &self,
        params: &Value,
    ) -> Result<(Arc<Thread<E::Session>>, Goal, Option<NewTurn<E::Session>>), (i64, String)> {
        let objective = params["objective"].as_str().map(str::trim);
        if objective.is_some_and(|o| o.is_empty() || o.encode_utf16().count() > GOAL_LIMIT) {
            return Err(invalid(format!(
                "goal objective must have 1 to {GOAL_LIMIT} characters"
            )));
        }
        if !params["tokenBudget"].is_null() {
            return Err(invalid("goal token budgets are not supported"));
        }
        let pause = match &params["status"] {
            Value::Null => false,
            Value::String(status) if status == "active" => false,
            Value::String(status) if status == "paused" => true,
            _ => return Err(invalid("goal status must be active or paused")),
        };
        if objective.is_none() && params["status"].is_null() {
            return Err(invalid("objective or status is required"));
        }
        let (thread, current) = self.goal_thread(params).await?;
        // Resuming keeps the counts; a new objective starts them again.
        let resumed = current
            .clone()
            .filter(|goal| objective.is_none() && goal.finished_ms.is_none());
        let (update, kind, text) = match (objective, current) {
            (Some(objective), _) => (
                GoalUpdate::Set(objective.to_owned()),
                GoalTurn::Set,
                objective.to_owned(),
            ),
            (None, None) => return Err(invalid("cannot update goal: no goal exists")),
            (None, Some(goal)) if pause => {
                if goal.finished_ms.is_none() {
                    self.change_goal(&thread, GoalUpdate::Pause).await?;
                }
                thread.state.lock().unwrap().checking = None;
                let goal = self.read_goal(&thread).await?.unwrap_or(goal);
                return Ok((thread, goal, None));
            }
            (None, Some(goal)) => match goal.status {
                GoalStatus::Complete => {
                    return Err(invalid("the goal is complete; set a new objective"))
                }
                // A finished goal is set again, now that the user says it can go on.
                GoalStatus::Blocked => (
                    GoalUpdate::Set(goal.objective.clone()),
                    GoalTurn::Set,
                    goal.objective,
                ),
                GoalStatus::Active | GoalStatus::Paused => (
                    GoalUpdate::Resume,
                    GoalTurn::Resume,
                    format!("Continue toward the goal: {}", goal.objective),
                ),
            },
        };
        if !pause {
            if kind == GoalTurn::Resume {
                self.change_goal(&thread, GoalUpdate::Resume).await?;
            }
            let input = json!([{"type": "text", "text": text, "text_elements": []}]);
            if let Some(turn) = self.begin_turn(&thread, input, json!(text), Some(kind)) {
                let goal = Goal {
                    status: GoalStatus::Active,
                    ..resumed.unwrap_or_else(|| Goal {
                        objective: text,
                        status: GoalStatus::Active,
                        tokens_used: 0,
                        started_ms: now_ms(),
                        finished_ms: None,
                    })
                };
                if kind == GoalTurn::Set {
                    thread.state.lock().unwrap().starting_goal = Some(goal.clone());
                }
                return Ok((thread, goal, Some(turn)));
            }
        }
        // The running turn ends with a check of the new goal.
        self.change_goal(&thread, update).await?;
        if pause {
            self.change_goal(&thread, GoalUpdate::Pause).await?;
        }
        let goal = self
            .read_goal(&thread)
            .await?
            .ok_or_else(|| internal("the goal was not saved"))?;
        Ok((thread, goal, None))
    }

    /// Returns whether the turn completed and the thread is still in use.
    async fn run_one_turn(self: &Arc<Self>, turn: NewTurn<E::Session>) -> bool {
        let NewTurn {
            thread,
            turn_id,
            started_at,
            content,
            input,
            client_user_message_id,
            claim,
            control,
            goal,
        } = turn;
        let tid = thread.id.clone();
        self.notify(
            method::TURN_STARTED,
            json!({"threadId": tid, "turn": turn_json(&turn_id, Vec::new(), "notLoaded", "inProgress", None, Some(started_at), None)}),
        );
        self.notify(
            method::THREAD_STATUS_CHANGED,
            json!({"threadId": tid, "status": {"type": "active", "activeFlags": []}}),
        );
        let mut projector = Projector::new(&tid, &turn_id, &thread.cwd);
        let compact = content == "/compact";
        if compact {
            self.notify("item/started", json!({"threadId":tid,"turnId":turn_id,"item":{"type":"contextCompaction","id":format!("{turn_id}-compact")}}));
        } else if goal != Some(GoalTurn::Step) {
            let user = json!({"type": "userMessage", "id": format!("{turn_id}-user"), "clientId": client_user_message_id, "content": input});
            for note in projector.whole(user) {
                self.send(note);
            }
        }
        let mut request = self.turn_request(&thread, content, goal).await;
        if self.out.is_none() || claim.is_some() {
            request.app_input = thread.instance.as_ref().map(|instance| {
                json!({
                    "incarnation":instance, "turn":turn_id, "id":format!("{turn_id}-user"),
                    "clientId":client_user_message_id, "claim":claim.as_ref().map(|c| &c.receipt)
                })
            });
        }
        let declined = Arc::new(Mutex::new(HashSet::new()));
        let mut approvals = tokio::task::JoinSet::new();
        let (events_tx, mut events) = mpsc::unbounded_channel();
        let run = self
            .engine
            .turn(&thread.worker, request, events_tx, control);
        tokio::pin!(run);
        let outcome = loop {
            tokio::select! {
                biased;
                Some(event) = events.recv() => self.forward(&thread, &mut projector, event, &declined, &mut approvals),
                Some(_) = approvals.join_next(), if !approvals.is_empty() => {},
                outcome = &mut run => break outcome,
            }
        };
        while let Ok(event) = events.try_recv() {
            self.forward(&thread, &mut projector, event, &declined, &mut approvals);
        }
        // Retire withdrawn requests before idle/completed, never in the next turn.
        while approvals.join_next().await.is_some() {}
        projector.declined = declined.lock().unwrap().clone();
        let outcome = outcome.and_then(|stop| {
            if let Some(delivery) = &claim {
                self.check_delivery(&thread, delivery)?;
            }
            Ok(stop)
        });
        let (status, error) = match &outcome {
            Ok(Stop::EndTurn | Stop::MaxTokens) => ("completed", None),
            Ok(Stop::Cancelled) => ("interrupted", None),
            Err(error) => ("failed", Some(format!("{error:#}"))),
        };
        for note in projector.finish() {
            self.send(note);
        }
        if compact {
            self.notify("item/completed", json!({"threadId":tid,"turnId":turn_id,"item":{"type":"contextCompaction","id":format!("{turn_id}-compact")}}));
        }
        if status != "completed" && self.goal_is_active(&thread).await {
            let _ = self.change_goal(&thread, GoalUpdate::Pause).await;
        }
        self.announce_goal(&thread).await;
        let notify_queue = claim.is_some() && status != "completed";
        let (pending_name, closed) = {
            let mut state = thread.state.lock().unwrap();
            if status != "completed" {
                self.pause_queue(&thread, &mut state, claim.as_ref());
            }
            drop(claim);
            state.active = None;
            state.starting_goal = None;
            state.waiting = 0;
            let name = std::mem::take(&mut state.name_pending)
                .then(|| state.name.clone())
                .flatten();
            (name, !state.subscribed)
        };
        if notify_queue {
            self.notify(method::THREAD_QUEUE_CHANGED, json!({"threadId":tid}));
        }
        if let Some(name) = pending_name {
            let id = tid.clone();
            let _ = self.blocking(move |engine| engine.rename(&id, &name)).await;
        }
        let completed_at = now_secs();
        let error = error.map(|message| json!({"message": message, "codexErrorInfo": null, "additionalDetails": null, "misalignment": null}));
        let mut done = turn_json(
            &turn_id,
            Vec::new(),
            "notLoaded",
            status,
            error,
            Some(started_at),
            Some(completed_at),
        );
        done["durationMs"] = json!((completed_at - started_at) * 1000);
        self.notify(
            method::THREAD_STATUS_CHANGED,
            json!({"threadId": tid, "status": {"type": "idle"}}),
        );
        self.notify(
            method::TURN_COMPLETED,
            json!({"threadId": tid, "turn": done}),
        );
        if closed {
            self.notify_closed(&tid);
        }
        status == "completed" && !closed
    }

    fn forward(
        self: &Arc<Self>,
        thread: &Arc<Thread<E::Session>>,
        projector: &mut Projector,
        event: TurnEvent,
        declined: &Arc<Mutex<HashSet<String>>>,
        approvals: &mut tokio::task::JoinSet<()>,
    ) {
        projector.declined = declined.lock().unwrap().clone();
        let notes = match event {
            TurnEvent::Text(delta) => projector.text(TextKind::Agent, &delta),
            TurnEvent::Thinking(delta) => projector.text(TextKind::Reasoning, &delta),
            TurnEvent::ToolStart { id, name, input } => projector.tool_start(&id, &name, &input),
            TurnEvent::ToolResult { id, failed, output } => {
                let tool = projector.tools.get(&id).map(|tool| tool.name.as_str());
                if let Some(mode) = tool
                    .filter(|_| !failed)
                    .and_then(|tool| planned_mode(tool, &output))
                {
                    thread.state.lock().unwrap().set_permission_mode(mode);
                }
                projector.tool_result(&id, failed, &output)
            }
            TurnEvent::Permission {
                id,
                name,
                input,
                reply,
            } => {
                let notes = projector.tool_start(&id, &name, &input);
                let (method, params) = projector.approval(&id, &name, &input);
                let server = self.clone();
                let thread = thread.clone();
                let declined = declined.clone();
                approvals.spawn(async move {
                    let mut reply = reply;
                    let Some(decision) = server.ask(&thread, method, params, &mut reply).await
                    else {
                        return;
                    };
                    let verdict = match decision.as_str() {
                        "accept" => Verdict::Once,
                        "acceptForSession" => Verdict::Session,
                        _ => Verdict::Deny,
                    };
                    if verdict == Verdict::Deny {
                        declined.lock().unwrap().insert(id);
                    }
                    let _ = reply.send(verdict);
                    if decision == "cancel" {
                        if let Some(active) = &mut thread.state.lock().unwrap().active {
                            active.interrupt();
                        }
                    }
                });
                notes
            }
        };
        for note in notes {
            self.send(note);
        }
    }

    /// A withdrawn request is not a user decline. Both paths clear waiting
    /// state and close the same prompt on all subscribed clients.
    async fn ask(
        &self,
        thread: &Thread<E::Session>,
        method: &'static str,
        params: Value,
        reply: &mut oneshot::Sender<Verdict>,
    ) -> Option<String> {
        if reply.is_closed() {
            return None;
        }
        let request_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.set_waiting(thread, 1);
        self.request_approval(
            &thread.id,
            request_id,
            json!(Request::new(request_id, method, params)),
            tx,
        );
        let decision = tokio::select! {
            biased;
            _ = reply.closed() => {
                self.routes.lock().unwrap().pending.remove(&request_id);
                None
            }
            response = rx => Some(response.ok()
                .and_then(|response| response["result"]["decision"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "decline".to_owned())),
        };
        self.set_waiting(thread, -1);
        self.notify(
            method::REQUEST_RESOLVED,
            json!({"threadId": thread.id, "requestId": request_id}),
        );
        decision
    }

    fn set_waiting(&self, thread: &Thread<E::Session>, change: isize) {
        let status = {
            let mut state = thread.state.lock().unwrap();
            state.waiting = state.waiting.saturating_add_signed(change);
            // Resolve the request, but don't announce a return to active work
            // when the next status is idle. A live mode change still resumes.
            if state
                .active
                .as_ref()
                .is_none_or(|active| active.interrupting)
            {
                return;
            }
            status_value(&state)
        };
        self.notify(
            method::THREAD_STATUS_CHANGED,
            json!({"threadId": thread.id, "status": status}),
        );
    }

    fn turn_steer(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let thread = self
            .loaded(&id)
            .ok_or_else(|| invalid("no active turn to steer"))?;
        let content = sdk_content(&self.options, &params["input"])?;
        let mut state = thread.state.lock().unwrap();
        let active = state
            .active
            .as_mut()
            .ok_or_else(|| invalid("no active turn to steer"))?;
        if let Some(expected) = params["expectedTurnId"].as_str() {
            if expected != active.turn_id {
                return Err(invalid(format!(
                    "expected active turn id {expected} but found {}",
                    active.turn_id
                )));
            }
        }
        let turn_id = active.turn_id.clone();
        let item_id = uuid::Uuid::new_v4().to_string();
        let identity = thread.instance.as_ref().filter(|_| self.out.is_none()).map(|instance| {
            json!({"incarnation":instance,"turn":turn_id,"id":item_id,"clientId":params["clientUserMessageId"]})
        });
        active
            .control
            .send(Control::Steer(content, identity))
            .map_err(|_| invalid("no active turn to steer"))?;
        drop(state);
        let item = json!({"type": "userMessage", "id": item_id, "clientId": params["clientUserMessageId"], "content": params["input"]});
        for note in Projector::new(&id, &turn_id, &thread.cwd).whole(item) {
            self.send(note);
        }
        Ok(json!({"turnId": turn_id}))
    }

    fn turn_interrupt(&self, params: &Value) -> RpcResult {
        let id = thread_id(params)?;
        let thread = self
            .loaded(&id)
            .ok_or_else(|| invalid("no active turn to interrupt"))?;
        let mut state = thread.state.lock().unwrap();
        let active = state
            .active
            .as_mut()
            .ok_or_else(|| invalid("no active turn to interrupt"))?;
        // A turn id read from history differs from the live one; the thread
        // has only one running turn either way.
        active.interrupt();
        Ok(json!({}))
    }
}

fn effort_param(params: &Value) -> Option<&str> {
    params["effort"]
        .as_str()
        .or_else(|| params["reasoningEffort"].as_str())
}

/// Applies the settings a thread or turn request may carry.
fn apply_settings(
    state: &mut ThreadState,
    params: &Value,
    cwd: &Path,
    default_effort: Option<&str>,
) {
    if let Some(model) = params["model"].as_str().filter(|m| !m.is_empty()) {
        state.model = Some(model.to_owned());
    }
    if let Some(effort) = effort_param(params) {
        // Going back to the default replaces the effort of earlier turns.
        state.effort = dcl_effort(effort)
            .or(default_effort)
            .or(Some(DEFAULT_EFFORT))
            .map(str::to_owned);
    }
    if !params["approvalPolicy"].is_null() {
        state.approval = params["approvalPolicy"].clone();
        // The latest choice counts, whichever way the client made it.
        state.permission_mode = None;
    }
    if let Some(mode) = params["permissionMode"].as_str().and_then(known_mode) {
        state.set_permission_mode(mode);
    }
    for key in ["sandboxPolicy", "sandbox"] {
        if !params[key].is_null() {
            state.sandbox = sandbox_policy(&params[key], cwd);
            state.sandbox_mode = sandbox_mode(&state.sandbox);
        }
    }
}

/// A Codex `SandboxPolicy` from a policy object or a `SandboxMode` name.
fn sandbox_policy(value: &Value, cwd: &Path) -> Value {
    match value.as_str() {
        Some("danger-full-access") => json!({"type": "dangerFullAccess"}),
        Some("read-only") => json!({"type": "readOnly", "networkAccess": false}),
        Some(_) => json!({"type": "workspaceWrite", "writableRoots": [cwd], "networkAccess": false,
                          "excludeTmpdirEnvVar": false, "excludeSlashTmp": false}),
        None => value.clone(),
    }
}

/// The `--sandbox` mode for a Codex `SandboxPolicy`. `workspaceWrite` is
/// dcl's default and clients send it routinely, so it passes nothing: the
/// child's settings decide, and a platform without a sandbox backend still
/// runs commands (an explicit mode would refuse them). An external sandbox
/// already confines the server, so dcl adds none.
fn sandbox_mode(policy: &Value) -> Option<&'static str> {
    match policy["type"].as_str()? {
        "readOnly" => Some("read-only"),
        "dangerFullAccess" | "externalSandbox" => Some("danger-full-access"),
        _ => None,
    }
}

/// The dcl permission mode for a Codex approval policy. `never` runs tools
/// without asking, except that a read-only sandbox refuses whatever would
/// need approval; `on-request` (or none) uses auto mode; any other policy,
/// such as `untrusted`, asks.
fn permission_mode(approval: &Value, sandbox: &Value) -> &'static str {
    // `on-request` is Codex's default: routine work runs without asking, as
    // in dcl's auto mode, and risky calls still come to the client.
    if approval.is_null() || approval == "on-request" {
        return "auto";
    }
    match (approval.as_str(), sandbox["type"].as_str()) {
        (Some("never"), Some("readOnly")) => "dont-ask",
        (Some("never"), _) => "bypass",
        _ => "ask",
    }
}

/// A permission mode by its dcl name, also as written in tool results.
fn known_mode(name: &str) -> Option<&'static str> {
    let name = name.replace('_', "-");
    PERMISSION_MODES
        .iter()
        .find_map(|(id, ..)| (*id == name).then_some(*id))
}

/// The mode a session is in after a finished planning tool.
fn planned_mode(tool: &str, output: &str) -> Option<&'static str> {
    if !matches!(tool, "EnterPlanMode" | "ExitPlanMode") {
        return None;
    }
    let output: Value = serde_json::from_str(output).ok()?;
    known_mode(output["mode"].as_str()?)
}

fn dcl_effort(codex: &str) -> Option<&'static str> {
    match codex {
        "none" => Some("off"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

fn codex_effort(dcl: &str) -> String {
    if dcl == "off" {
        "none".to_owned()
    } else {
        dcl.to_owned()
    }
}

fn goal_json(thread: &str, goal: &Goal) -> Value {
    let end = goal.finished_ms.unwrap_or_else(now_ms);
    json!({
        "threadId": thread,
        "objective": goal.objective,
        "status": match goal.status {
            GoalStatus::Active => "active",
            GoalStatus::Paused => "paused",
            GoalStatus::Blocked => "blocked",
            GoalStatus::Complete => "complete",
        },
        "tokenBudget": null,
        "tokensUsed": goal.tokens_used,
        "timeUsedSeconds": (end - goal.started_ms).max(0) / 1000,
        "createdAt": goal.started_ms / 1000,
        "updatedAt": end / 1000,
    })
}

fn status_value(state: &ThreadState) -> Value {
    match &state.active {
        Some(_) if state.waiting > 0 => {
            json!({"type": "active", "activeFlags": ["waitingOnApproval"]})
        }
        Some(_) => json!({"type": "active", "activeFlags": []}),
        None if !state.subscribed => json!({"type": "notLoaded"}),
        None => json!({"type": "idle"}),
    }
}

fn page(params: &Value) -> Result<(usize, usize), (i64, String)> {
    let offset = match params["cursor"].as_str() {
        Some(cursor) => cursor
            .parse::<usize>()
            .map_err(|_| invalid("invalid cursor"))?,
        None => 0,
    };
    let limit = params["limit"]
        .as_u64()
        .map_or(25, |limit| limit.clamp(1, 100) as usize);
    Ok((offset, limit))
}

fn project_json(
    id: &str,
    name: &str,
    roots: &[PathBuf],
    created: i64,
    updated: i64,
    position: usize,
) -> Value {
    json!({
        "id": id, "name": name, "roots": roots.iter().map(|root| json!({"path": root})).collect::<Vec<_>>(),
        "metadata": {}, "position": position, "createdAt": created, "updatedAt": updated, "recencyAt": null,
    })
}

/// Codex `Model` entries for every enabled text model of every enabled provider.
fn model_entries(models: &Models) -> Vec<Value> {
    let default = models.default.as_deref();
    let default_effort = models.default_effort.as_deref().map(codex_effort);
    let options = |efforts: &[String]| -> Vec<Value> {
        efforts
            .iter()
            .map(|effort| json!({"reasoningEffort": effort, "description": ""}))
            .collect()
    };
    let general = options(&EFFORTS.map(str::to_owned));
    let mut entries: Vec<Value> = models
        .entries
        .iter()
        .map(|model| {
            let id = &model.id;
            let (efforts, effort) = match &model.efforts {
                Some(efforts) => {
                    let names: Vec<String> = efforts.iter().map(|e| codex_effort(e)).collect();
                    (options(&names), model.default_effort.as_deref().map(codex_effort))
                }
                None => (general.clone(), default_effort.clone()),
            };
            json!({
                "id": id, "model": id, "upgrade": null, "upgradeInfo": null, "availabilityNux": null,
                "displayName": model.name, "description": "", "modelSpecialty": null,
                "hidden": false, "supportedReasoningEfforts": efforts,
                // Not a listed effort when dcl has no saved default, so a
                // client leaves the effort to dcl.
                "defaultReasoningEffort": effort.as_deref().unwrap_or("default"),
                "inputModalities": model.input, "supportsPersonality": false, "multiAgentVersion": null,
                "additionalSpeedTiers": [], "serviceTiers": [], "defaultServiceTier": null,
                "availableAccessPrograms": null, "isDefault": Some(id.as_str()) == default,
            })
        })
        .collect();
    if let Some(default) =
        default.filter(|default| !entries.iter().any(|entry| entry["id"] == *default))
    {
        // An alias or temporary provider is still the model turns use.
        let mut entry = entries.first().cloned().unwrap_or_else(|| {
            json!({"upgrade": null, "upgradeInfo": null, "availabilityNux": null, "description": "", "modelSpecialty": null,
                   "hidden": false, "inputModalities": ["text"],
                   "supportsPersonality": false, "multiAgentVersion": null, "additionalSpeedTiers": [],
                   "serviceTiers": [], "defaultServiceTier": null, "availableAccessPrograms": null})
        });
        entry["id"] = json!(default);
        entry["model"] = json!(default);
        entry["displayName"] = json!(default);
        entry["inputModalities"] = json!(models.default_input);
        entry["supportedReasoningEfforts"] = json!(general);
        entry["defaultReasoningEffort"] = json!(default_effort.as_deref().unwrap_or("default"));
        entry["isDefault"] = json!(true);
        entries.insert(0, entry);
    }
    entries
}

struct ThreadView<'a> {
    id: &'a str,
    git_info: &'a Value,
    cwd: &'a Path,
    name: Option<&'a str>,
    model: Option<&'a str>,
    effort: Option<String>,
    created_at: i64,
    updated_at: i64,
    status: Value,
    forked_from: Option<&'a str>,
    turns: Vec<Value>,
}

fn thread_json(view: &ThreadView) -> Value {
    json!({
        "id": view.id, "sessionId": view.id, "forkedFromId": view.forked_from, "parentThreadId": null,
        "preview": view.name.unwrap_or(""), "ephemeral": false, "section": null, "sectionEnteredAt": null,
        "projectId": null, "historyMode": "legacy", "modelProvider": "deepseek-code", "model": view.model,
        "reasoningEffort": view.effort, "createdAt": view.created_at, "updatedAt": view.updated_at,
        "recencyAt": null, "status": view.status, "path": null, "cwd": view.cwd,
        "cliVersion": VERSION, "originator": null, "source": "appServer", "threadSource": null,
        "agentNickname": null, "agentRole": null, "gitInfo": view.git_info, "name": view.name, "turns": view.turns,
    })
}

fn turn_json(
    id: &str,
    items: Vec<Value>,
    view: &str,
    status: &str,
    error: Option<Value>,
    started: Option<i64>,
    completed: Option<i64>,
) -> Value {
    json!(protocol::Turn {
        id: id.to_owned(),
        root_turn_id: None,
        items,
        items_view: view.to_owned(),
        status: status.to_owned(),
        error,
        started_at: started,
        completed_at: completed,
        duration_ms: None,
    })
}

/// SDK user content for Codex `UserInput` items: a plain string for text,
/// or text and `image_url` blocks when images are attached.
fn sdk_content(options: &Options, input: &Value) -> RpcResult {
    let mut blocks = Vec::new();
    for item in input.as_array().into_iter().flatten() {
        match item["type"].as_str().unwrap_or("") {
            "text" => blocks.extend(
                item["text"]
                    .as_str()
                    .map(|text| json!({"type": "text", "text": text})),
            ),
            "image" => {
                let url = item["url"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing image URL"))?;
                blocks.push(json!({"type": "image_url", "image_url": {"url": url}}));
            }
            "localImage" => {
                let path = item["path"]
                    .as_str()
                    .ok_or_else(|| invalid("Missing image path"))?;
                blocks.push(
                    (options.local_image)(Path::new(path))
                        .map_err(|e| invalid(format!("Cannot attach image {path}: {e}")))?,
                );
            }
            "mention" => blocks.extend(
                item["path"]
                    .as_str()
                    .map(|path| json!({"type": "text", "text": format!("@{path}")})),
            ),
            "skill" => blocks.extend(
                item["name"]
                    .as_str()
                    .map(|name| json!({"type": "text", "text": format!("/{name}")})),
            ),
            // Dropping it would leave the model answering without the input.
            other => return Err(invalid(format!("Unsupported input type: {other:?}"))),
        }
    }
    if blocks.iter().any(|block| block["type"] != "text") {
        (options.normalize_images)(&Value::Array(blocks))
            .map_err(|e| invalid(format!("Invalid image input: {e}")))
    } else {
        Ok(json!(content_text(&Value::Array(blocks))))
    }
}

/// Codex `UserInput` items for stored user content.
fn user_inputs(content: &Value) -> Vec<Value> {
    match content {
        Value::String(text) => vec![json!({"type": "text", "text": text, "text_elements": []})],
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => Some(json!({"type": "text", "text": block["text"], "text_elements": []})),
                "image_url" => Some(json!({"type": "image", "url": block["image_url"]["url"]})),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Native history uses the message id. Shared clients need the same ids as
/// the live projection, including any steered inputs in the same turn.
fn history_turns(messages: &[Value]) -> Vec<Value> {
    let mut turns: Vec<Value> = Vec::new();
    let mut live = None;
    let mut native_turn = None;
    let mut sequence = 0;
    for message in messages {
        let id = message["id"].as_str().unwrap_or("");
        let created = message["created_at"].as_str().map(secs);
        if message["is_compact_boundary"].as_bool().unwrap_or(false) {
            if let Some(turn) = turns.last_mut() {
                turn["items"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"type": "contextCompaction", "id": id}));
            }
            continue;
        }
        let role = message["role"].as_str().unwrap_or("");
        if role == "user" {
            let input = &message["app_input"];
            native_turn = None;
            live = input["turn"].as_str();
            let item_id = input["id"].as_str().unwrap_or(id);
            // The engine wrote a goal's next step, so it is no user message.
            let items = if message["goal_step"] == true {
                Vec::new()
            } else {
                vec![
                    json!({"type": "userMessage", "id": item_id, "clientId": input["clientId"], "content": user_inputs(&message["content"])}),
                ]
            };
            if let Some(last) = turns
                .last_mut()
                .filter(|turn| live.is_some() && turn["id"] == input["turn"])
            {
                last["items"].as_array_mut().unwrap().extend(items);
                continue;
            }
            sequence = 0;
            turns.push(turn_json(
                live.unwrap_or(id),
                items,
                "full",
                "completed",
                None,
                created,
                None,
            ));
            continue;
        }
        if role != "assistant" {
            continue;
        }
        // TurnTimer records an empty assistant even if setup failed before
        // admitting a user row. Do not invent a turn or fail the previous one.
        let record = &message["turn"];
        let execution = record["turnId"].as_str();
        let parts = answer_parts(message);
        let text = content_text(&message["content"]);
        if (turns.is_empty() || native_turn.is_some() && native_turn != execution)
            && matches!(record["status"].as_str(), Some("failed" | "cancelled"))
            && parts.is_empty()
            && text.trim().is_empty()
        {
            continue;
        }
        native_turn = execution;
        if turns.is_empty() {
            turns.push(turn_json(
                id,
                Vec::new(),
                "full",
                "completed",
                None,
                created,
                None,
            ));
        }
        let turn = turns.last_mut().unwrap();
        let items = turn["items"].as_array_mut().unwrap();
        let mut thoughts = 0;
        let mut text_id = |fallback: String| match live {
            Some(turn) => {
                sequence += 1;
                format!("{turn}-{sequence}")
            }
            None => fallback,
        };
        for part in parts {
            let call = match part {
                AnswerPart::Call(call) => call,
                AnswerPart::Thinking(text) => {
                    thoughts += 1;
                    items.push(json!({"type": "reasoning", "id": text_id(format!("{id}-reasoning-{thoughts}")), "summary": [], "content": [text]}));
                    continue;
                }
            };
            let status = match call["status"].as_str() {
                Some("done") => "completed",
                _ => "failed",
            };
            items.push(tool_item(
                call["id"].as_str().unwrap_or(""),
                call["name"].as_str().unwrap_or("tool"),
                &call["input"],
                status,
                call["result"].as_str(),
                None,
            ));
            for input in call["app_steers"].as_array().into_iter().flatten() {
                items.push(
                    json!({"type":"userMessage", "id":input["id"], "clientId":input["clientId"],
                    "content": user_inputs(&input["content"])}),
                );
            }
        }
        if !text.trim().is_empty() {
            items.push(json!({"type": "agentMessage", "id": text_id(id.to_owned()), "text": text, "phase": null, "memoryCitation": null}));
        }
        if record.is_object() {
            turn["status"] = json!(match record["status"].as_str() {
                Some("failed") => "failed",
                Some("cancelled") => "interrupted",
                Some("running") => "inProgress",
                _ => "completed",
            });
            if let Some(started) = record["startedAt"].as_str() {
                turn["startedAt"] = json!(secs(started));
            }
            if let Some(ended) = record["endedAt"].as_str() {
                turn["completedAt"] = json!(secs(ended));
            }
            if let Some(elapsed) = record["elapsedMs"].as_u64() {
                turn["durationMs"] = json!(elapsed);
            }
        }
    }
    for turn in &mut turns {
        for item in turn["items"].as_array_mut().unwrap() {
            clip_item(item);
        }
    }
    turns
}

/// Shortens the long texts of a replayed item: reasoning and tool output.
fn clip_item(item: &mut Value) {
    let fields: &[&[&str]] = match item["type"].as_str() {
        Some("reasoning") => &[&["content", "0"]],
        Some("commandExecution") => &[&["aggregatedOutput"]],
        Some("dynamicToolCall") => &[&["output"], &["contentItems", "0", "text"]],
        Some("mcpToolCall") => &[&["result", "content", "0", "text"], &["error", "message"]],
        _ => &[],
    };
    for path in fields {
        let found = path
            .iter()
            .try_fold(&mut *item, |value, key| match key.parse::<usize>() {
                Ok(index) => value.get_mut(index),
                Err(_) => value.get_mut(*key),
            });
        if let Some(value) = found {
            if let Some(clipped) = value
                .as_str()
                .and_then(|text| clip(text, HISTORY_TEXT_LIMIT))
            {
                *value = json!(clipped);
            }
        }
    }
}

/// The start and end of a text longer than `limit` bytes, with the size of
/// the omitted middle; `None` when it fits.
fn clip(text: &str, limit: usize) -> Option<String> {
    if text.len() <= limit {
        return None;
    }
    let half = limit / 2;
    let mut head = half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - half;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    let omitted = text[head..tail].chars().count();
    Some(format!(
        "{}\n\n[… {omitted} characters omitted …]\n\n{}",
        &text[..head],
        &text[tail..]
    ))
}

fn mcp_name(name: &str) -> Option<(&str, &str)> {
    name.strip_prefix("mcp__")?.split_once("__")
}

fn is_file_tool(name: &str) -> bool {
    matches!(
        name,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "ApplyPatch"
    )
}

/// Lines prefixed for a minimal diff.
fn prefixed(text: &str, prefix: char) -> String {
    text.lines()
        .map(|line| format!("{prefix}{line}\n"))
        .collect()
}

/// Codex `FileUpdateChange`s described by a file tool's input.
fn file_changes(name: &str, input: &Value) -> Vec<Value> {
    let path = input["file_path"]
        .as_str()
        .or_else(|| input["notebook_path"].as_str())
        .unwrap_or("");
    let update = json!({"type": "update", "move_path": null});
    match name {
        "Write" => vec![
            json!({"path": path, "kind": {"type": "add"}, "diff": prefixed(input["content"].as_str().unwrap_or(""), '+')}),
        ],
        "Edit" => {
            let diff = prefixed(input["old_string"].as_str().unwrap_or(""), '-')
                + &prefixed(input["new_string"].as_str().unwrap_or(""), '+');
            vec![json!({"path": path, "kind": update, "diff": diff})]
        }
        "MultiEdit" => {
            let diff: String = input["edits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|edit| {
                    prefixed(edit["old_string"].as_str().unwrap_or(""), '-')
                        + &prefixed(edit["new_string"].as_str().unwrap_or(""), '+')
                })
                .collect();
            vec![json!({"path": path, "kind": update, "diff": diff})]
        }
        "NotebookEdit" => vec![
            json!({"path": path, "kind": update, "diff": prefixed(input["new_source"].as_str().unwrap_or(""), '+')}),
        ],
        _ => patch_changes(
            input["patch"]
                .as_str()
                .or_else(|| input["input"].as_str())
                .unwrap_or(""),
        ),
    }
}

/// One change per file section of an apply_patch document.
fn patch_changes(patch: &str) -> Vec<Value> {
    let mut changes: Vec<Value> = Vec::new();
    for line in patch.lines() {
        let header = [
            ("*** Add File: ", "add"),
            ("*** Delete File: ", "delete"),
            ("*** Update File: ", "update"),
        ]
        .iter()
        .find_map(|(prefix, kind)| line.strip_prefix(prefix).map(|path| (path.trim(), *kind)));
        if let Some((path, kind)) = header {
            let kind = if kind == "update" {
                json!({"type": "update", "move_path": null})
            } else {
                json!({"type": kind})
            };
            changes.push(json!({"path": path, "kind": kind, "diff": ""}));
        } else if let Some(path) = line.strip_prefix("*** Move to: ") {
            if let Some(change) = changes.last_mut() {
                change["kind"]["move_path"] = json!(path.trim());
            }
        } else if line != "*** Begin Patch" && line != "*** End Patch" {
            if let Some(change) = changes.last_mut() {
                let diff = change["diff"].as_str().unwrap_or("").to_owned() + line + "\n";
                change["diff"] = json!(diff);
            }
        }
    }
    changes
}

/// The Codex item for one dcl tool call. `status` is a command status
/// (`inProgress`, `completed`, `failed` or `declined`).
fn tool_item(
    id: &str,
    name: &str,
    input: &Value,
    status: &str,
    output: Option<&str>,
    duration: Option<i64>,
) -> Value {
    let plain = |output: &str| headless::tool_output(output);
    if name == "Bash" {
        let command = input["command"].as_str().unwrap_or("");
        let (aggregated, exit_code) = match output
            .map(|output| shell_result(output).unwrap_or_else(|| (output.to_owned(), None)))
        {
            Some((text, code)) => (Some(text), code),
            None => (None, None),
        };
        return json!({
            "type": "commandExecution", "id": id, "command": command, "cwd": input["cwd"].as_str(), "processId": null,
            "source": "agent", "status": status, "commandActions": [{"type": "unknown", "command": command}],
            "aggregatedOutput": aggregated, "exitCode": exit_code, "durationMs": duration,
        });
    }
    if is_file_tool(name) {
        return json!({"type": "fileChange", "id": id, "changes": file_changes(name, input), "status": status});
    }
    // MCP and dynamic tool calls have no declined status.
    let status = if status == "declined" {
        "failed"
    } else {
        status
    };
    let failed = status == "failed";
    if let Some((server, tool)) = mcp_name(name) {
        let finished = output.is_some() && status != "inProgress";
        let result = (finished && !failed).then(|| json!({"content": [{"type": "text", "text": output.map(plain)}], "structuredContent": null, "_meta": null}));
        let error = (finished && failed).then(|| json!({"message": output.map(plain)}));
        return json!({
            "type": "mcpToolCall", "id": id, "server": server, "tool": tool, "status": status, "arguments": input,
            "result": result, "error": error, "durationMs": duration,
        });
    }
    let text = output.map(plain);
    json!({
        "type": "dynamicToolCall", "id": id, "namespace": null, "tool": name, "arguments": input, "status": status,
        "contentItems": text.as_ref().map(|text| json!([{"type": "inputText", "text": text}])),
        "success": (status != "inProgress").then_some(!failed), "durationMs": duration,
        // Read by clients that show a tool result as plain output.
        "output": text,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextKind {
    Agent,
    Reasoning,
}

struct OpenText {
    kind: TextKind,
    id: String,
    text: String,
}

struct OpenTool {
    name: String,
    input: Value,
    started_ms: i64,
}

/// Turns one live turn's events into Codex item notifications.
struct Projector {
    thread: String,
    turn: String,
    cwd: PathBuf,
    open: Option<OpenText>,
    tools: HashMap<String, OpenTool>,
    /// Tool calls the client declined.
    declined: HashSet<String>,
    next: usize,
}

impl Projector {
    fn new(thread: &str, turn: &str, cwd: &Path) -> Self {
        Self {
            thread: thread.to_owned(),
            turn: turn.to_owned(),
            cwd: cwd.to_owned(),
            open: None,
            tools: HashMap::new(),
            declined: HashSet::new(),
            next: 0,
        }
    }

    fn started(&self, item: Value) -> Value {
        notification(
            method::ITEM_STARTED,
            json!({"item": item, "threadId": self.thread, "turnId": self.turn, "startedAtMs": now_ms()}),
        )
    }

    fn completed(&self, item: Value) -> Value {
        notification(
            method::ITEM_COMPLETED,
            json!({"item": item, "threadId": self.thread, "turnId": self.turn, "completedAtMs": now_ms()}),
        )
    }

    /// An item that starts and completes at once.
    fn whole(&self, item: Value) -> Vec<Value> {
        vec![self.started(item.clone()), self.completed(item)]
    }

    fn text_item(open: &OpenText) -> Value {
        match open.kind {
            TextKind::Agent => {
                json!({"type": "agentMessage", "id": open.id, "text": open.text, "phase": null, "memoryCitation": null})
            }
            TextKind::Reasoning => {
                let content: Vec<&str> = if open.text.is_empty() {
                    Vec::new()
                } else {
                    vec![&open.text]
                };
                json!({"type": "reasoning", "id": open.id, "summary": [], "content": content})
            }
        }
    }

    fn close_text(&mut self) -> Vec<Value> {
        match self.open.take() {
            Some(open) => vec![self.completed(Self::text_item(&open))],
            None => Vec::new(),
        }
    }

    fn text(&mut self, kind: TextKind, delta: &str) -> Vec<Value> {
        let mut notes = Vec::new();
        if self.open.as_ref().is_some_and(|open| open.kind != kind) {
            notes.extend(self.close_text());
        }
        if self.open.is_none() {
            self.next += 1;
            let open = OpenText {
                kind,
                id: format!("{}-{}", self.turn, self.next),
                text: String::new(),
            };
            notes.push(self.started(Self::text_item(&open)));
            self.open = Some(open);
        }
        let open = self.open.as_mut().unwrap();
        open.text.push_str(delta);
        let id = open.id.clone();
        notes.push(match kind {
            TextKind::Agent => notification(
                method::AGENT_MESSAGE_DELTA,
                json!({"threadId": self.thread, "turnId": self.turn, "itemId": id, "delta": delta}),
            ),
            TextKind::Reasoning => notification(
                method::REASONING_DELTA,
                json!({"threadId": self.thread, "turnId": self.turn, "itemId": id, "delta": delta, "contentIndex": 0}),
            ),
        });
        notes
    }

    fn item(&self, id: &str, tool: &OpenTool, status: &str, output: Option<&str>) -> Value {
        let mut input = tool.input.clone();
        if tool.name == "Bash" && input["cwd"].is_null() && input.is_object() {
            input["cwd"] = json!(self.cwd);
        }
        let duration = (status != "inProgress").then(|| now_ms() - tool.started_ms);
        tool_item(id, &tool.name, &input, status, output, duration)
    }

    fn tool_start(&mut self, id: &str, name: &str, input: &Value) -> Vec<Value> {
        if self.tools.contains_key(id) {
            return Vec::new();
        }
        let mut notes = self.close_text();
        let tool = OpenTool {
            name: name.to_owned(),
            input: input.clone(),
            started_ms: now_ms(),
        };
        notes.push(self.started(self.item(id, &tool, "inProgress", None)));
        self.tools.insert(id.to_owned(), tool);
        notes
    }

    fn tool_result(&mut self, id: &str, failed: bool, output: &str) -> Vec<Value> {
        let mut notes = self.tool_start(id, "tool", &json!({}));
        let tool = self.tools.remove(id).unwrap();
        let status = if self.declined.contains(id) {
            "declined"
        } else if failed {
            "failed"
        } else {
            "completed"
        };
        notes.push(self.completed(self.item(id, &tool, status, Some(output))));
        notes
    }

    /// The approval request for a pending tool call.
    fn approval(&self, id: &str, name: &str, input: &Value) -> (&'static str, Value) {
        let mut params = json!({"threadId": self.thread, "turnId": self.turn, "itemId": id, "startedAtMs": now_ms()});
        if is_file_tool(name) {
            params["reason"] = json!(format!("{name} wants to change files"));
            return (method::FILE_APPROVAL, params);
        }
        let command = match input["command"].as_str() {
            Some(command) if name == "Bash" => command.to_owned(),
            _ => format!("{name} {input}"),
        };
        params["kind"] = json!("command");
        params["approvalId"] = Value::Null;
        params["environmentId"] = Value::Null;
        params["command"] = json!(command);
        params["cwd"] = json!(self.cwd);
        params["commandActions"] = json!([{"type": "unknown", "command": command}]);
        if name != "Bash" {
            params["reason"] = json!(format!("{name} needs approval"));
        }
        (method::COMMAND_APPROVAL, params)
    }

    /// Completes everything still open when the turn ends; unfinished tools failed.
    fn finish(&mut self) -> Vec<Value> {
        let mut notes = self.close_text();
        let mut open: Vec<(String, OpenTool)> = self.tools.drain().collect();
        open.sort_by_key(|(_, tool)| tool.started_ms);
        for (id, tool) in open {
            let status = if self.declined.contains(&id) {
                "declined"
            } else {
                "failed"
            };
            notes.push(self.completed(self.item(&id, &tool, status, None)));
        }
        notes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn eof_interrupts_a_resumed_turn_even_if_dispatch_is_still_queued() {
        struct Saved;
        impl Engine for Saved {
            type Session = ();

            fn history(&self, id: &str) -> Result<Option<(Conversation, Vec<Value>)>> {
                assert_eq!(id, "saved");
                let row = Conversation {
                    id: id.into(),
                    workspace_path: Some(std::env::current_dir()?.display().to_string()),
                    ..Default::default()
                };
                Ok(Some((row, Vec::new())))
            }

            async fn turn(
                &self,
                _: &(),
                request: headless::TurnRequest,
                _: headless::Events,
                mut control: headless::Controls,
            ) -> Result<Stop> {
                assert!(request.resume);
                assert!(matches!(control.try_recv(), Ok(Control::Cancel)));
                Ok(Stop::Cancelled)
            }
        }

        let input = br#"{"id":1,"method":"turn/start","params":{"threadId":"saved","input":[{"type":"text","text":"go"}]}}"#;
        let mut output = Vec::new();
        serve(Saved, Options::default(), &input[..], &mut output)
            .await
            .unwrap();
        let last = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .last()
            .unwrap();
        let done: Value = serde_json::from_str(last).unwrap();
        assert_eq!(done["method"], method::TURN_COMPLETED);
        assert_eq!(done["params"]["turn"]["status"], "interrupted");
    }

    fn methods(notes: &[Value]) -> Vec<&str> {
        notes
            .iter()
            .map(|note| note["method"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn live_events_become_items_in_order() {
        let mut projector = Projector::new("t", "turn", Path::new("/w"));
        let mut notes = projector.text(TextKind::Reasoning, "plan");
        notes.extend(projector.text(TextKind::Agent, "Hel"));
        notes.extend(projector.text(TextKind::Agent, "lo"));
        notes.extend(projector.tool_start("b1", "Bash", &json!({"command":"echo hi"})));
        notes.extend(projector.tool_result(
            "b1",
            false,
            r#"{"exit_code":0,"stdout":"hi\n","stderr":""}"#,
        ));
        notes.extend(projector.tool_start(
            "w1",
            "Write",
            &json!({"file_path":"/w/a.txt","content":"x"}),
        ));
        projector.declined.insert("w1".into());
        notes.extend(projector.finish());
        assert_eq!(
            methods(&notes),
            [
                "item/started",
                "item/reasoning/textDelta",
                "item/completed",
                "item/started",
                "item/agentMessage/delta",
                "item/agentMessage/delta",
                "item/completed",
                "item/started",
                "item/completed",
                "item/started",
                "item/completed"
            ]
        );
        assert_eq!(notes[2]["params"]["item"]["content"], json!(["plan"]));
        assert_eq!(
            notes[6]["params"]["item"],
            json!({"type":"agentMessage","id":"turn-2","text":"Hello","phase":null,"memoryCitation":null})
        );
        let command = &notes[8]["params"]["item"];
        assert_eq!(command["type"], "commandExecution");
        assert_eq!(command["status"], "completed");
        assert_eq!(command["aggregatedOutput"], "hi\n");
        assert_eq!(command["exitCode"], 0);
        assert_eq!(command["cwd"], "/w");
        let write = &notes[10]["params"]["item"];
        assert_eq!(write["type"], "fileChange");
        assert_eq!(write["status"], "declined");
        assert_eq!(
            write["changes"][0],
            json!({"path":"/w/a.txt","kind":{"type":"add"},"diff":"+x\n"})
        );
        assert!(notes
            .iter()
            .all(|note| note["params"]["turnId"] == "turn" && note["params"]["threadId"] == "t"));
    }

    #[test]
    fn tools_map_to_codex_item_types() {
        let mcp = tool_item(
            "m",
            "mcp__docs__search",
            &json!({"q":"x"}),
            "completed",
            Some("found"),
            Some(5),
        );
        assert_eq!(
            (
                mcp["type"].as_str(),
                mcp["server"].as_str(),
                mcp["tool"].as_str()
            ),
            (Some("mcpToolCall"), Some("docs"), Some("search"))
        );
        assert_eq!(mcp["result"]["content"][0]["text"], "found");
        let failed = tool_item(
            "m",
            "mcp__docs__search",
            &json!({}),
            "declined",
            Some("no"),
            None,
        );
        assert_eq!(
            (
                failed["status"].as_str(),
                failed["error"]["message"].as_str()
            ),
            (Some("failed"), Some("no"))
        );
        let read = tool_item(
            "r",
            "Read",
            &json!({"file_path":"a"}),
            "completed",
            Some("text"),
            None,
        );
        assert_eq!(read["type"], "dynamicToolCall");
        assert_eq!(read["success"], true);
        assert_eq!(read["output"], "text");
        let running = tool_item("r", "Read", &json!({}), "inProgress", None, None);
        assert!(running["success"].is_null() && running["contentItems"].is_null());
        let edit = tool_item(
            "e",
            "Edit",
            &json!({"file_path":"f","old_string":"a","new_string":"b"}),
            "completed",
            Some("ok"),
            None,
        );
        assert_eq!(edit["changes"][0]["diff"], "-a\n+b\n");
    }

    #[test]
    fn apply_patch_sections_become_changes() {
        let patch = "*** Begin Patch\n*** Update File: a.rs\n*** Move to: b.rs\n@@\n-x\n+y\n*** Add File: c.rs\n+new\n*** Delete File: d.rs\n*** End Patch";
        let changes = patch_changes(patch);
        assert_eq!(changes.len(), 3);
        assert_eq!(
            changes[0],
            json!({"path":"a.rs","kind":{"type":"update","move_path":"b.rs"},"diff":"@@\n-x\n+y\n"})
        );
        assert_eq!(changes[1]["kind"], json!({"type":"add"}));
        assert_eq!(changes[2]["kind"], json!({"type":"delete"}));
    }

    #[test]
    fn approvals_use_the_codex_request_for_the_tool() {
        let projector = Projector::new("t", "turn", Path::new("/w"));
        let (method, params) = projector.approval("b", "Bash", &json!({"command":"ls"}));
        assert_eq!(method, "item/commandExecution/requestApproval");
        assert_eq!(
            (
                params["command"].as_str(),
                params["kind"].as_str(),
                params["itemId"].as_str()
            ),
            (Some("ls"), Some("command"), Some("b"))
        );
        let (method, params) = projector.approval("w", "Write", &json!({"file_path":"a"}));
        assert_eq!(method, "item/fileChange/requestApproval");
        assert_eq!(params["threadId"], "t");
        let (method, params) = projector.approval("f", "WebFetch", &json!({"url":"u"}));
        assert_eq!(method, "item/commandExecution/requestApproval");
        assert!(params["command"].as_str().unwrap().starts_with("WebFetch "));
    }

    #[test]
    fn replay_reuses_live_ids_without_merging_identical_native_prompts() {
        let messages = json!([
            {"id":"u1","role":"user","content":"same", "app_input":{"turn":"live","id":"live-user","clientId":"phone"}},
            {"id":"a1","role":"assistant","thinking":"think"},
            {"id":"u2","role":"user","content":"same", "app_input":{"turn":"live","id":"steer","clientId":"web"}},
            {"id":"a2","role":"assistant","content":"done"},
            {"id":"u3","role":"user","content":"same"},
            {"id":"a3","role":"assistant","content":"done"}
        ]);
        let turns = history_turns(messages.as_array().unwrap());
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0]["id"], "live");
        let items = &turns[0]["items"];
        assert_eq!(items[0]["id"], "live-user");
        assert_eq!(items[0]["clientId"], "phone");
        assert_eq!(items[1]["id"], "live-1");
        assert_eq!(items[2]["id"], "steer");
        assert_eq!(items[2]["clientId"], "web");
        assert_eq!(items[3]["id"], "live-2");
        assert_eq!(turns[1]["id"], "u3");
        assert_eq!(turns[1]["items"][1]["id"], "a3");
    }

    #[test]
    fn empty_setup_failures_do_not_create_or_relabel_replayed_turns() {
        let messages = json!([
            {"id":"a0","role":"assistant","turn":{"turnId":"before","status":"failed"}},
            {"id":"u1","role":"user","content":"accepted"},
            {"id":"a1","role":"assistant","content":"ok","turn":{"turnId":"ok","status":"completed"}},
            {"id":"a2","role":"assistant","turn":{"turnId":"between","status":"failed"}},
            {"id":"u2","role":"user","content":"also accepted"},
            {"id":"a3","role":"assistant","turn":{"turnId":"after","status":"failed"}}
        ]);
        let turns = history_turns(messages.as_array().unwrap());
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0]["status"], "completed");
        assert_eq!(turns[1]["status"], "failed");
    }

    #[test]
    fn long_replayed_texts_keep_their_start_and_end() {
        assert_eq!(clip("short", 16), None);
        // Multi-byte characters are never split.
        let clipped = clip(&"字".repeat(10), 8).unwrap();
        assert!(
            clipped.starts_with("字\n\n[… 8 characters omitted …]"),
            "{clipped}"
        );
        assert!(clipped.ends_with("…]\n\n字"), "{clipped}");

        let thinking = format!("first{}last", "x".repeat(100_000));
        let output = format!("top{}bottom", "y".repeat(100_000));
        let shell = json!({"exit_code":0,"stdout":output,"stderr":""}).to_string();
        let messages = json!([
            {"id":"u1","role":"user","content":"go"},
            {"id":"a1","role":"assistant","content":"ok","thinking":thinking,
             "tool_calls":[
                {"id":"b1","name":"Bash","input":{"command":"cat big"},"result":shell,"status":"done"},
                {"id":"r1","name":"Read","input":{"file_path":"big"},"result":output,"status":"done"},
                {"id":"m1","name":"mcp__srv__tool","input":{},"result":output,"status":"done"}]}
        ]);
        let turns = history_turns(messages.as_array().unwrap());
        let items = turns[0]["items"].as_array().unwrap();
        let texts = [
            &items[1]["content"][0],
            &items[2]["aggregatedOutput"],
            &items[3]["output"],
            &items[3]["contentItems"][0]["text"],
            &items[4]["result"]["content"][0]["text"],
        ];
        for text in texts {
            let text = text.as_str().unwrap();
            assert!(text.len() < HISTORY_TEXT_LIMIT + 100, "{}", text.len());
            assert!(text.contains("characters omitted"));
        }
        assert!(texts[0].as_str().unwrap().starts_with("first"));
        assert!(texts[0].as_str().unwrap().ends_with("last"));
        assert!(texts[1].as_str().unwrap().ends_with("bottom"));
        // Short texts stay as they are.
        assert_eq!(items[5]["text"], "ok");
    }

    #[test]
    fn history_groups_messages_into_turns() {
        let messages = json!([
            {"id":"u1","role":"user","content":"run it","created_at":"2026-12-05T00:00:00+00:00"},
            {"id":"a1","role":"assistant","content":"Done.","thinking":"plan",
             "turn":{"turnId":"x","startedAt":"2026-12-05T00:00:00+00:00","endedAt":"2026-12-05T00:00:03+00:00","elapsedMs":3000,"status":"completed"},
             "tool_calls":[{"id":"b1","name":"Bash","input":{"command":"echo hi"},"result":"{\"exit_code\":0,\"stdout\":\"hi\\n\",\"stderr\":\"\"}","status":"done"}]},
            {"id":"c1","role":"user","content":"summary","is_compact_boundary":true},
            {"id":"u2","role":"user","content":[{"type":"text","text":"look"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA"}}]},
            {"id":"a2","role":"assistant","content":"","turn":{"turnId":"y","startedAt":"2026-12-05T00:01:00+00:00","status":"cancelled"},
             "tool_calls":[{"id":"w1","name":"Write","input":{"file_path":"a"},"result":null,"status":"running"}]}
        ]);
        let turns = history_turns(messages.as_array().unwrap());
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0]["id"], "u1");
        assert_eq!(turns[0]["status"], "completed");
        assert_eq!(turns[0]["durationMs"], 3000);
        let kinds: Vec<_> = turns[0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "userMessage",
                "reasoning",
                "commandExecution",
                "agentMessage",
                "contextCompaction"
            ]
        );
        assert_eq!(
            turns[0]["items"][0]["content"],
            json!([{"type":"text","text":"run it","text_elements":[]}])
        );
        assert_eq!(turns[0]["items"][2]["id"], "b1");
        let stepped = json!([{"id":"a1","role":"assistant","content":"ok","thinking":"one\n\ntwo\n\nthree",
            "thinking_steps":[{"text":"one","before":"b1"},{"text":"two","before":"b2"},{"text":"three","before":null}],
            "tool_calls":[{"id":"b1","name":"Bash","input":{},"status":"done"},{"id":"b2","name":"Bash","input":{},"status":"done"}]}]);
        let items = history_turns(stepped.as_array().unwrap())[0]["items"].clone();
        let ids: Vec<_> = items
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "a1-reasoning-1",
                "b1",
                "a1-reasoning-2",
                "b2",
                "a1-reasoning-3",
                "a1"
            ]
        );
        assert_eq!(items[2]["content"], json!(["two"]));
        assert_eq!(turns[0]["items"][2]["aggregatedOutput"], "hi\n");
        assert_eq!(turns[1]["status"], "interrupted");
        assert_eq!(
            turns[1]["items"][0]["content"][1],
            json!({"type":"image","url":"data:image/png;base64,AA"})
        );
        assert_eq!(turns[1]["items"][1]["status"], "failed");
    }

    #[test]
    fn user_input_becomes_sdk_content() {
        let path = "sample.png";
        const URL: &str = "data:image/png;base64,AA";
        let options = Options {
            local_image: |path| {
                assert_eq!(path, Path::new("sample.png"));
                Ok(json!({"type":"image_url","image_url":{"url":URL}}))
            },
            ..Default::default()
        };
        let sdk_content = |input: &Value| super::sdk_content(&options, input);
        let url = URL;
        assert_eq!(
            sdk_content(&json!([{"type":"text","text":"hi","text_elements":[]}])).unwrap(),
            json!("hi")
        );
        for image in [
            json!({"type":"image","url":url}),
            json!({"type":"localImage","path":path}),
        ] {
            assert_eq!(
                sdk_content(&json!([{"type":"text","text":"see"}, image])).unwrap(),
                json!([{"type":"text","text":"see"},{"type":"image_url","image_url":{"url":url}}])
            );
        }
        assert_eq!(
            sdk_content(&json!([{"type":"mention","name":"a","path":"/w/a.rs"}])).unwrap(),
            json!("@/w/a.rs")
        );
        for unknown in [json!({"type":"audio","url":url}), json!({"text":"hi"})] {
            assert!(sdk_content(&json!([{"type":"text","text":"see"}, unknown])).is_err());
        }
    }

    #[test]
    fn sandbox_policies_map_to_dcl_sandbox_modes() {
        let cwd = Path::new("/w");
        for (sent, mode) in [
            (json!("read-only"), Some("read-only")),
            (json!("workspace-write"), None),
            (json!("danger-full-access"), Some("danger-full-access")),
            (json!({"type":"readOnly"}), Some("read-only")),
            (
                json!({"type":"externalSandbox"}),
                Some("danger-full-access"),
            ),
            (json!({"type":"somethingNew"}), None),
        ] {
            assert_eq!(sandbox_mode(&sandbox_policy(&sent, cwd)), mode, "{sent}");
        }
    }

    #[test]
    fn approval_policies_map_to_permission_modes() {
        assert_eq!(
            permission_mode(&json!("never"), &json!({"type":"dangerFullAccess"})),
            "bypass"
        );
        assert_eq!(
            permission_mode(&json!("never"), &json!({"type":"workspaceWrite"})),
            "bypass"
        );
        assert_eq!(
            permission_mode(
                &json!("never"),
                &json!({"type":"readOnly","networkAccess":false})
            ),
            "dont-ask"
        );
        assert_eq!(
            permission_mode(&json!("on-request"), &json!({"type":"workspaceWrite"})),
            "auto"
        );
        assert_eq!(permission_mode(&Value::Null, &Value::Null), "auto");
        assert_eq!(
            permission_mode(&json!("untrusted"), &json!({"type":"workspaceWrite"})),
            "ask"
        );
        assert_eq!(
            permission_mode(&json!({"granular":{}}), &json!({"type":"dangerFullAccess"})),
            "ask"
        );
        assert_eq!(
            sandbox_policy(&json!("danger-full-access"), Path::new("/w")),
            json!({"type":"dangerFullAccess"})
        );
        assert_eq!(
            sandbox_policy(&json!("workspace-write"), Path::new("/w"))["writableRoots"],
            json!(["/w"])
        );
        assert_eq!(dcl_effort("none"), Some("off"));
        assert_eq!(dcl_effort("minimal"), Some("minimal"));
        assert_eq!(dcl_effort("ultra"), None);
        assert_eq!(codex_effort("off"), "none");
    }

    #[test]
    fn models_list_enabled_text_models_and_the_default() {
        let model = |id: &str, input: &[&str]| headless::Model {
            id: format!("ds::{id}"),
            name: id.to_owned(),
            input: Some(input.iter().map(|s| s.to_string()).collect()),
            ..Default::default()
        };
        let mut models = Models {
            entries: vec![
                model("flash", &["text"]),
                model("vl", &["text", "image", "pdf", "audio", "video"]),
            ],
            default: Some("ds::vl".into()),
            ..Default::default()
        };
        let entries = model_entries(&models);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            (entries[0]["id"].as_str(), entries[0]["isDefault"].as_bool()),
            (Some("ds::flash"), Some(false))
        );
        assert_eq!(
            entries[1]["inputModalities"],
            json!(["text", "image", "pdf", "audio", "video"])
        );
        assert_eq!(entries[1]["isDefault"], true);
        assert_eq!(entries[0]["defaultReasoningEffort"], "default");
        models.default = Some("sonnet".into());
        models.default_effort = Some("high".into());
        let alias = model_entries(&models);
        assert_eq!(
            (alias[0]["id"].as_str(), alias[0]["isDefault"].as_bool()),
            (Some("sonnet"), Some(true))
        );
        assert_eq!(alias[1]["defaultReasoningEffort"], "high");
    }

    #[test]
    fn each_model_lists_its_own_efforts() {
        let model = |id: &str, efforts: Option<&[&str]>, default: Option<&str>| headless::Model {
            id: id.to_owned(),
            efforts: efforts.map(|e| e.iter().map(|s| s.to_string()).collect()),
            default_effort: default.map(str::to_owned),
            ..Default::default()
        };
        let entries = model_entries(&Models {
            entries: vec![
                model("plain", Some(&[]), None),
                model("some", Some(&["off", "high"]), Some("high")),
                model("unknown", None, None),
            ],
            default: Some("alias".into()),
            default_effort: Some("medium".into()),
            ..Default::default()
        });
        let listed = |at: usize| {
            let efforts = entries[at]["supportedReasoningEfforts"].as_array().unwrap();
            let names: Vec<_> = efforts
                .iter()
                .map(|e| e["reasoningEffort"].clone())
                .collect();
            (names, entries[at]["defaultReasoningEffort"].clone())
        };
        let general: Vec<Value> = EFFORTS.iter().map(|e| json!(e)).collect();
        assert_eq!(listed(0), (general.clone(), json!("medium")), "alias");
        assert_eq!(listed(1), (vec![], json!("default")));
        assert_eq!(
            listed(2),
            (vec![json!("none"), json!("high")], json!("high"))
        );
        assert_eq!(listed(3), (general, json!("medium")));
    }

    #[test]
    fn planning_tools_report_the_mode_they_leave_behind() {
        let approved = r#"{"approved":true,"mode":"accept_edits"}"#;
        assert_eq!(planned_mode("ExitPlanMode", approved), Some("accept-edits"));
        assert_eq!(
            planned_mode("EnterPlanMode", r#"{"mode":"plan"}"#),
            Some("plan")
        );
        assert_eq!(planned_mode("Bash", approved), None);
        assert_eq!(planned_mode("ExitPlanMode", "not JSON"), None);
    }
}
