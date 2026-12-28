//! Headless turns and saved-session reads shared by the stdio protocol
//! servers (`dcl acp`, `dcl app-server`).
//!
//! Each session keeps one `dcl -p` child in SDK stream-json mode across its
//! turns, so the real engine, tools, permissions and persisted session are
//! shared with `dcl` and Desktop, and startup (MCP servers included) is paid
//! once rather than on every turn. The child's frames become [`TurnEvent`]s;
//! the caller answers tool approvals and may steer or cancel the turn through
//! [`Control`].
use anyhow::{Context, Result};
use deepseek_code_core::{
    db::{
        conversation_repo::ConversationRow,
        message_repo::StepThinking,
        project_repo::ProjectRow,
        session_store::{
            settings::{Effort, PREFERENCES},
            ProjectEdit, Projects,
        },
    },
    executable::{self, START_ERROR},
    native_engine::{
        effort::EffortPolicy,
        provider_manager::{catalog_input, Provider},
    },
    runtime::RuntimePaths,
    services::session_goals,
};
use deepseek_code_headless::{
    Control, Controls, Conversation, Engine, Events, Goal, GoalStatus, GoalTurn, GoalUpdate, Model,
    Models, Project, Stop, TurnEvent, TurnRequest, Verdict,
};
use serde_json::{json, Value};
use std::{collections::HashMap, path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot, Mutex},
    time::Instant,
};

/// How long an interrupted turn may take to record its cancellation, and an
/// idle child to exit after its input closes.
const GRACE: Duration = Duration::from_secs(10);
/// How long a stop requested before the turn started may wait for it.
const START_GRACE: Duration = Duration::from_secs(60);
/// An unused child is closed after this long, so idle sessions do not keep
/// their MCP servers running.
const IDLE: Duration = Duration::from_secs(10 * 60);

pub struct DclEngine(pub RuntimePaths);

mod migrate_app_server;
mod queue_store;
use queue_store::create_app_session;

pub fn migrate_app_server(paths: &RuntimePaths) -> Result<()> {
    migrate_app_server::migrate(paths)
}

/// Each request's reasoning with the first shown call that request or a later
/// one made, so steps keep their order even when a request made no call.
fn thinking_steps(
    steps: &[StepThinking],
    requests: &HashMap<String, String>,
    message: &Value,
) -> Value {
    let prefix = message["id"].as_str().unwrap_or_default();
    let mut before = vec![Value::Null; steps.len()];
    let mut next = 0;
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        let id = call["id"].as_str().unwrap_or_default();
        let request = requests
            .get(&format!("{prefix}:{id}"))
            .or_else(|| requests.get(id));
        let step = request.and_then(|r| steps[next..].iter().position(|s| s.request_id == *r));
        if let Some(step) = step {
            before[next..=next + step].fill(call["id"].clone());
            next += step + 1;
        }
    }
    steps
        .iter()
        .zip(before)
        .map(|(step, before)| json!({"text": step.thinking, "before": before}))
        .collect()
}

impl Engine for DclEngine {
    type Session = Worker;

    async fn turn(
        &self,
        session: &Worker,
        request: TurnRequest,
        events: Events,
        control: Controls,
    ) -> Result<Stop> {
        session
            .run(self.0.data_dir.clone(), request, events, control)
            .await
    }

    fn saved(&self, id: &str) -> bool {
        self.0
            .open_stores()
            .and_then(|stores| stores.global().conversation(id))
            .is_ok_and(|row| row.is_some())
    }

    fn create_thread(&self, id: &str, cwd: &std::path::Path) -> Result<Option<String>> {
        let session = create_app_session(&self.0, id, cwd)?;
        Ok(Some(session.incarnation().to_owned()))
    }

    fn thread_instance(&self, id: &str) -> Result<Option<String>> {
        let session = self.0.open_stores()?.open_session(id)?;
        Ok(Some(session.incarnation().to_owned()))
    }

    fn thread_metadata(&self, id: &str) -> Result<Option<(PathBuf, Value)>> {
        let stores = self.0.open_stores()?;
        let Some(cwd) = stores
            .global()
            .conversation(id)?
            .and_then(|row| row.workspace_path)
        else {
            return Ok(None);
        };
        Ok(Some((
            PathBuf::from(cwd),
            stores.open_session(id)?.app_git_info()?,
        )))
    }

    fn save_thread_metadata(&self, id: &str, instance: Option<&str>, git: &Value) -> Result<()> {
        self.bound_session(id, instance)?.save_app_git_info(git)
    }

    fn lock_thread_queue(&self, instance: &str) -> Result<std::fs::File> {
        self.claim_lock(instance)
    }

    fn thread_queue(&self, id: &str, instance: Option<&str>) -> Result<Option<(i64, Value)>> {
        self.bound_session(id, instance)?.app_queue().map(Some)
    }

    fn save_thread_queue(
        &self,
        id: &str,
        instance: &str,
        revision: i64,
        queue: &Value,
    ) -> Result<()> {
        self.bound_session(id, Some(instance))?
            .save_app_queue(revision, queue)
    }

    fn pause_thread_queue(&self, id: &str, instance: &str, claim: Option<&Value>) -> Result<()> {
        self.bound_session(id, Some(instance))?
            .pause_app_queue(claim)
    }

    fn history(&self, id: &str) -> Result<Option<(Conversation, Vec<Value>)>> {
        let stores = self.0.open_stores()?;
        if stores.global().conversation(id)?.is_none() {
            return Ok(None);
        }
        // Pin before reading: never combine old messages with a replacement
        // instance or its identities during delete/recreate.
        let session = stores.open_session(id)?;
        let (row, mut messages) = session.scoped_stores().conversation_history(id)?;
        let Some(row) = row else {
            return Ok(None);
        };
        session.read(|history| {
            for message in &mut messages {
                let Some(id) = message["id"].as_str().map(str::to_owned) else {
                    continue;
                };
                if message["role"] == "user" {
                    if history
                        .message_metadata(&id)?
                        .is_some_and(|data| data["promptOrigin"] == "goal_continuation")
                    {
                        message["goal_step"] = json!(true);
                    }
                    if let Some(identity) = history.app_input(&id)? {
                        message["app_input"] = identity;
                    }
                } else if message["role"] == "assistant" {
                    let steps = history.step_thinkings(&id)?;
                    let requests = history.tool_request_ids(&id)?;
                    message["thinking_steps"] = thinking_steps(&steps, &requests, message);
                    for call in message
                        .get_mut("tool_calls")
                        .and_then(Value::as_array_mut)
                        .into_iter()
                        .flatten()
                    {
                        let Some(key) = call["id"].as_str() else {
                            continue;
                        };
                        let mut delivered = history.delivered_inputs(&format!("{id}:{key}"))?;
                        if delivered.is_empty() {
                            delivered = history.delivered_inputs(key)?;
                        }
                        let mut steers = Vec::new();
                        for input in delivered {
                            let Some(message_id) = input.message_id else {
                                continue;
                            };
                            if let Some(mut identity) = history.app_input(&message_id)? {
                                identity["content"] = input.content;
                                steers.push(identity);
                            }
                        }
                        if !steers.is_empty() {
                            call["app_steers"] = Value::Array(steers);
                        }
                    }
                }
            }
            Ok(())
        })?;
        let mut row = conversation(row);
        row.effort = session
            .read(|r| r.setting(PREFERENCES))?
            .and_then(|saved| effort_name(saved.effort));
        row.instance = Some(session.incarnation().to_owned());
        Ok(Some((row, messages)))
    }

    fn sessions(&self) -> Result<Vec<Conversation>> {
        Ok(self
            .0
            .list_published_sessions()?
            .into_iter()
            .map(conversation)
            .collect())
    }

    fn models(&self) -> Models {
        let default_effort = crate::config::default_effort(&self.0)
            .ok()
            .flatten()
            .and_then(|effort| effort_name(Some(effort)));
        let entries = model_catalog(
            &self.0.providers().unwrap_or_default(),
            default_effort.as_deref(),
        );
        let default = configured_default(&self.0);
        let default_input = default
            .as_deref()
            .filter(|id| !entries.iter().any(|m| m.id == *id))
            .and_then(catalog_input);
        Models {
            entries,
            default,
            default_effort,
            default_input,
        }
    }

    fn auto_classifier_configured(&self) -> Option<bool> {
        let context = crate::services::context(&self.0).ok()?;
        Some(
            deepseek_code_core::permissions::auto_config::load(&context)
                .is_ok_and(|config| config.enabled && config.classifier.is_some()),
        )
    }

    fn projects(&self) -> Result<Vec<Project>> {
        Ok(self
            .0
            .open_stores()?
            .projects()?
            .into_iter()
            .filter(|p| !p.is_archived)
            .map(project)
            .collect())
    }

    fn create_project(&self, name: String, root: PathBuf) -> Result<Project> {
        let stores = self.0.open_stores()?;
        let matches = |path: &str| {
            PathBuf::from(path)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(path))
                == root
        };
        // Creating the same root again returns the existing project.
        let existing = stores.projects()?.into_iter().find(|project| {
            !project.is_archived && project.folders.iter().any(|folder| matches(&folder.path))
        });
        let row = match existing {
            Some(row) => row,
            None => stores.create_project(
                &uuid::Uuid::new_v4().to_string(),
                &ProjectEdit {
                    name: Some(name),
                    folders: Some(vec![root.display().to_string()]),
                    ..Default::default()
                },
            )?,
        };
        // Choosing this folder is the user's trust decision, not a grant for other roots.
        let folders: Vec<String> = row
            .folders
            .iter()
            .filter(|folder| !folder.trusted && matches(&folder.path))
            .map(|folder| folder.path.clone())
            .collect();
        Ok(project(if folders.is_empty() {
            row
        } else {
            stores.trust_project(&row.id, &folders)?
        }))
    }

    fn fork(&self, id: &str) -> Result<String> {
        self.0.open_stores()?.branch_conversation(id, None, None)
    }

    fn rename(&self, id: &str, name: &str) -> Result<()> {
        self.0.open_stores()?.rename_session(id, name)
    }

    fn archive(&self, id: &str, archived: bool) -> Result<()> {
        self.0
            .open_stores()?
            .open_session(id)?
            .set_archived(archived)
    }

    fn supports_goals(&self) -> bool {
        true
    }

    fn goal(&self, id: &str) -> Result<Option<Goal>> {
        // A thread without a message has no session yet.
        if !self.saved(id) {
            return Ok(None);
        }
        let goal = session_goals::latest(&self.0.open_stores()?.open_session(id)?, id)?;
        Ok(goal.map(|goal| Goal {
            status: match goal.state.as_str() {
                "achieved" => GoalStatus::Complete,
                "could not be achieved" => GoalStatus::Blocked,
                "paused" => GoalStatus::Paused,
                _ => GoalStatus::Active,
            },
            objective: goal.condition,
            tokens_used: goal.tokens,
            started_ms: goal.started_ms,
            finished_ms: goal.finished_ms,
        }))
    }

    fn update_goal(&self, id: &str, update: GoalUpdate) -> Result<()> {
        let stores = self.0.open_stores()?;
        let session = stores.open_session(id)?;
        match update {
            GoalUpdate::Set(objective) => {
                let workspace = stores
                    .global()
                    .conversation(id)?
                    .and_then(|row| row.workspace_path)
                    .context("The session has no working directory")?;
                crate::session_commands::set_goal(&self.0, &session, workspace.as_ref(), &objective)
            }
            GoalUpdate::Pause => {
                if let Some(goal) = session_goals::active(&session, id)? {
                    session_goals::pause(&session, id, &goal.id, "Paused by the user")?;
                }
                Ok(())
            }
            GoalUpdate::Resume => session_goals::begin_input(&session, id),
            GoalUpdate::Clear => {
                session_goals::clear_from_user(&session, id, "/goal clear").map(|_| ())
            }
        }
    }

    async fn next_goal_step(
        &self,
        session: &Worker,
        request: TurnRequest,
    ) -> Result<Option<String>> {
        session
            .next_goal_step(self.0.data_dir.clone(), request)
            .await
    }
}

/// Stores the client's choice where `/effort` does.
fn save_effort(launch: &Launch, effort: &str) -> Result<()> {
    let effort = match effort {
        "default" => None,
        level => Some(serde_json::from_value(json!(level))?),
    };
    let paths = RuntimePaths::new(launch.data_dir.clone())?;
    let session = paths.open_stores()?.open_session(&launch.session_id)?;
    let session = session.repository();
    let mut saved = session.preference(PREFERENCES)?.unwrap_or_default();
    if saved.effort != effort {
        saved.effort = effort;
        session.set_preference(PREFERENCES, Some(&saved))?;
    }
    Ok(())
}

fn effort_name(effort: Option<Effort>) -> Option<String> {
    serde_json::to_value(effort?)
        .ok()?
        .as_str()
        .map(str::to_owned)
}

fn conversation(row: ConversationRow) -> Conversation {
    Conversation {
        id: row.id,
        instance: None,
        effort: None,
        title: row.title,
        workspace_path: row.workspace_path,
        model: row
            .model
            .filter(|model| !model.is_empty())
            .map(|model| qualified(row.provider.as_deref(), model)),
        archived: row.archived,
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

fn project(row: ProjectRow) -> Project {
    Project {
        id: row.id,
        name: row.name,
        folders: row
            .folders
            .into_iter()
            .map(|folder| PathBuf::from(folder.path))
            .collect(),
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

/// The settings a child is started with; a turn with other settings gets a
/// new child.
#[derive(Clone, PartialEq, Eq)]
struct Launch {
    data_dir: PathBuf,
    cwd: PathBuf,
    session_id: String,
    model: Option<String>,
    effort: Option<String>,
    permission_mode: Option<String>,
    durable_approvals: bool,
    sandbox: Option<String>,
}

struct Process {
    launch: Launch,
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    idle_since: Instant,
}

impl Process {
    fn spawn(launch: Launch, resume: bool) -> Result<Self> {
        // This is the public stream-json SDK, not the private worker IPC.
        // New children can pick up an update without replacing warm sessions.
        let exe = executable::installed()?;
        let mut command = Command::new(exe);
        command
            .arg("--data-dir")
            .arg(&launch.data_dir)
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--replay-user-messages",
            ])
            .args(["--permission-prompt-tool", "stdio", "-C"])
            .arg(&launch.cwd);
        if launch.durable_approvals {
            command.arg("--durable-approvals");
        }
        if let Some(mode) = &launch.sandbox {
            command.args(["--sandbox", mode]);
        }
        if let Some(mode) = &launch.permission_mode {
            command.args(["--permission-mode", mode]);
        }
        if let Some(model) = &launch.model {
            command.args(["-m", model]);
        }
        // A resumed session keeps to its saved effort and ignores the flag.
        let effort = launch.effort.as_deref();
        if let Some(effort) = effort.filter(|e| !resume && *e != "default") {
            command.args(["--effort", effort]);
        }
        command.args([
            if resume { "--resume" } else { "--session-id" },
            &launch.session_id,
        ]);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let mut child = command.spawn().context(START_ERROR)?;
        let stdin = child.stdin.take().context("child stdin")?;
        let lines = BufReader::new(child.stdout.take().context("child stdout")?).lines();
        Ok(Self {
            launch,
            child,
            stdin,
            lines,
            idle_since: Instant::now(),
        })
    }

    /// Closes the child's input so it finishes by itself; one that does not
    /// is killed.
    async fn close(self) {
        let Self {
            mut child,
            stdin,
            lines,
            ..
        } = self;
        // Dropping is what closes the pipe; `shutdown` on a child's stdin does
        // not. Nothing reads further output, so the child must not block on a
        // full pipe either.
        drop(stdin);
        drop(lines);
        if tokio::time::timeout(GRACE, child.wait()).await.is_err() {
            let _ = child.kill().await;
        }
    }
}

/// One session's `dcl` child, kept between its turns. Clones share it.
#[derive(Clone, Default)]
pub struct Worker(Arc<Mutex<Option<Process>>>);

impl Worker {
    /// Runs one turn to its end, reusing the session's child when its
    /// settings still match. Events stop when this returns; a closed control
    /// channel does not cancel the turn.
    pub async fn run(
        &self,
        data_dir: PathBuf,
        request: TurnRequest,
        events: mpsc::UnboundedSender<TurnEvent>,
        control: mpsc::UnboundedReceiver<Control>,
    ) -> Result<Stop> {
        let mut slot = self.0.lock().await;
        let mut frame = user_frame(request.content.clone(), request.goal);
        if let Some(identity) = &request.app_input {
            frame["app_input"] = identity.clone();
        }
        let process = Self::ready(&mut slot, data_dir, request).await?;
        let outcome = turn(process, frame, events, control).await;
        match &outcome {
            // The child keeps serving the session; close it once it idles.
            Ok(_) | Err(TurnError::Failed(_)) => {
                process.idle_since = Instant::now();
                self.close_when_idle();
            }
            Err(TurnError::Broken(_)) => {
                if let Some(old) = slot.take() {
                    old.close().await;
                }
            }
        }
        outcome.map_err(TurnError::into_inner)
    }

    /// Has the child check the session goal between two turns.
    pub async fn next_goal_step(
        &self,
        data_dir: PathBuf,
        request: TurnRequest,
    ) -> Result<Option<String>> {
        let mut slot = self.0.lock().await;
        let process = Self::ready(&mut slot, data_dir, request).await?;
        let next = loop {
            let id = format!("goal-{}", uuid::Uuid::new_v4());
            write_frame(
                &mut process.stdin,
                &json!({"type":"control_request","request_id":id,"request":{"subtype":"next_goal_step"}}),
            )
            .await?;
            let reply = loop {
                let line = process.lines.next_line().await?;
                let line = line.context("dcl exited during the goal check")?;
                let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if frame["type"] == "control_response" && frame["response"]["request_id"] == id {
                    break frame["response"].clone();
                }
            };
            if reply["subtype"] == "success" {
                break reply["response"]["next"].as_str().map(str::to_owned);
            }
            let error = reply["error"].as_str().unwrap_or("The goal check failed");
            // The child is still finishing the turn whose result it sent.
            anyhow::ensure!(error.contains("require an idle session"), "{error}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        process.idle_since = Instant::now();
        self.close_when_idle();
        Ok(next)
    }

    /// The session's child, started again when its settings changed.
    async fn ready(
        slot: &mut Option<Process>,
        data_dir: PathBuf,
        request: TurnRequest,
    ) -> Result<&mut Process> {
        let launch = Launch {
            data_dir,
            cwd: request.cwd,
            session_id: request.session_id,
            model: request.model,
            effort: request.effort,
            permission_mode: request.permission_mode,
            durable_approvals: request.durable_approvals,
            sandbox: request.sandbox,
        };
        let reusable = match slot.as_mut() {
            Some(process) => process.launch == launch && process.child.try_wait()?.is_none(),
            None => false,
        };
        if !reusable {
            if let Some(old) = slot.take() {
                old.close().await;
            }
            if let Some(effort) = launch.effort.as_deref().filter(|_| request.resume) {
                save_effort(&launch, effort)?;
            }
            *slot = Some(Process::spawn(launch, request.resume)?);
        }
        Ok(slot.as_mut().expect("child started above"))
    }

    fn close_when_idle(&self) {
        let worker = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            tokio::time::sleep(IDLE).await;
            let Some(worker) = worker.upgrade() else {
                return;
            };
            // A running turn holds the lock and arranges its own check.
            let Ok(mut slot) = worker.try_lock() else {
                return;
            };
            if slot
                .as_ref()
                .is_some_and(|p| p.idle_since.elapsed() >= IDLE)
            {
                if let Some(process) = slot.take() {
                    process.close().await;
                }
            }
        });
    }
}

enum TurnError {
    /// The turn failed; the child is fine for the next one.
    Failed(anyhow::Error),
    /// The child can no longer be used.
    Broken(anyhow::Error),
}

impl TurnError {
    fn into_inner(self) -> anyhow::Error {
        match self {
            Self::Failed(error) | Self::Broken(error) => error,
        }
    }
}

fn broken(error: impl Into<anyhow::Error>) -> TurnError {
    TurnError::Broken(error.into())
}

async fn turn(
    process: &mut Process,
    message: Value,
    events: mpsc::UnboundedSender<TurnEvent>,
    mut control: mpsc::UnboundedReceiver<Control>,
) -> Result<Stop, TurnError> {
    let Process { stdin, lines, .. } = process;
    write_frame(stdin, &message)
        .await
        .context(START_ERROR)
        .map_err(broken)?;

    // Approvals are answered while the turn keeps streaming and stays cancellable.
    let mut answers = tokio::task::JoinSet::<(String, Verdict)>::new();
    let mut approvals = HashMap::<String, (Value, tokio::task::AbortHandle)>::new();
    let mut mode_changes = HashMap::<String, (String, oneshot::Sender<Result<()>>)>::new();
    let mut control_open = true;
    // dcl drops a message it has not started yet, unsaved; a stop asked for
    // before then waits for the turn to start, so the message is recorded
    // with the interrupted turn.
    let mut started = false;
    let mut cancel_asked: Option<Instant> = None;
    let mut interrupted: Option<Instant> = None;
    loop {
        let deadline = interrupted
            .map(|at| at + GRACE)
            .or(cancel_asked.map(|at| at + START_GRACE));
        tokio::select! {
            command = control.recv(), if control_open && cancel_asked.is_none() => match command {
                Some(Control::Cancel) => {
                    cancel_asked = Some(Instant::now());
                    answers.abort_all();
                    approvals.clear();
                    if started {
                        interrupt(stdin).await.map_err(broken)?;
                        interrupted = cancel_asked;
                    }
                }
                Some(Control::SetPermissionMode { mode, reply }) => {
                    let id = format!("mode-{}", uuid::Uuid::new_v4());
                    write_frame(stdin, &json!({"type":"control_request","request_id":id,
                        "request":{"subtype":"set_permission_mode","mode":mode}})).await.map_err(broken)?;
                    // A result racing the acknowledgement must not leave a reusable
                    // child whose actual mode differs from its launch settings.
                    process.launch.permission_mode = None;
                    mode_changes.insert(id, (mode, reply));
                }
                Some(Control::Steer(content, identity)) => {
                    let mut input = user_frame(content, None);
                    let uuid = uuid::Uuid::new_v4();
                    if let Some(identity) = identity {
                        input["uuid"] = json!(format!("app-steer:{uuid}"));
                        input["app_input"] = identity;
                    } else {
                        input["uuid"] = json!(uuid.to_string());
                    }
                    write_frame(stdin, &input).await.map_err(broken)?;
                }
                None => control_open = false,
            },
            // An interrupted turn that does not end in time takes its child with it.
            _ = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                return Err(broken(anyhow::anyhow!("dcl did not stop the turn in time")));
            }
            Some(answer) = answers.join_next(), if !answers.is_empty() => {
                let Ok((request_id, verdict)) = answer else { continue };
                let Some((request, _)) = approvals.remove(&request_id) else { continue };
                let behavior = permission_response(&request, verdict);
                write_frame(stdin, &json!({"type":"control_response","response":{
                    "subtype":"success","request_id":request_id,"response":behavior}})).await.map_err(broken)?;
            }
            line = lines.next_line() => {
                let Some(line) = line.map_err(broken)? else {
                    if !started {
                        return Err(broken(anyhow::anyhow!("{START_ERROR}: dcl exited before starting the turn")));
                    }
                    return Err(broken(anyhow::anyhow!("dcl exited before finishing the turn")));
                };
                let Ok(frame) = serde_json::from_str::<Value>(&line) else { continue };
                match frame["type"].as_str().unwrap_or("") {
                    "turn_timing" if frame["turn"]["status"] == "running" => {
                        started = true;
                        if cancel_asked.is_some() && interrupted.is_none() {
                            interrupt(stdin).await.map_err(broken)?;
                            interrupted = Some(Instant::now());
                        }
                    }
                    "text" => {
                        if let Some(delta) = frame["delta"].as_str().filter(|d| !d.is_empty()) {
                            let _ = events.send(TurnEvent::Text(delta.to_owned()));
                        }
                    }
                    "thinking" => {
                        let delta = frame["delta"].as_str().or_else(|| frame["thinking"].as_str());
                        if let Some(delta) = delta.filter(|d| !d.is_empty()) {
                            let _ = events.send(TurnEvent::Thinking(delta.to_owned()));
                        }
                    }
                    "tool_start" => {
                        let _ = events.send(TurnEvent::ToolStart {
                            id: frame["id"].as_str().unwrap_or("").to_owned(),
                            name: frame["name"].as_str().unwrap_or("tool").to_owned(),
                            input: frame["input"].clone(),
                        });
                    }
                    "tool_result" => {
                        let _ = events.send(TurnEvent::ToolResult {
                            id: frame["id"].as_str().unwrap_or("").to_owned(),
                            failed: frame["is_error"].as_bool().unwrap_or(false),
                            output: frame["output"].as_str().unwrap_or("").to_owned(),
                        });
                    }
                    "control_response" => {
                        let response = &frame["response"];
                        let id = response["request_id"].as_str().unwrap_or_default();
                        if let Some((mode, reply)) = mode_changes.remove(id) {
                            let result = if response["subtype"] == "success" {
                                process.launch.permission_mode = Some(mode);
                                Ok(())
                            } else {
                                Err(anyhow::anyhow!("{}", response["error"].as_str().unwrap_or("Permission mode change failed")))
                            };
                            let _ = reply.send(result);
                        }
                    }
                    "control_cancel_request" => {
                        // The engine resolved this prompt independently (e.g. a
                        // mode switch or hook). Withdraw just this approval.
                        let id = frame["request_id"].as_str().unwrap_or_default();
                        if let Some((_, task)) = approvals.remove(id) {
                            task.abort();
                        }
                    }
                    "control_request" if frame["request"]["subtype"] == "can_use_tool" && cancel_asked.is_none() => {
                        let Some(id) = frame["request_id"].as_str() else { continue };
                        let request = &frame["request"];
                        let (reply, verdict) = oneshot::channel();
                        let _ = events.send(TurnEvent::Permission {
                            id: request["tool_use_id"].as_str().unwrap_or("").to_owned(),
                            name: request["tool_name"].as_str().unwrap_or("tool").to_owned(),
                            input: request["input"].clone(),
                            reply,
                        });
                        let request_id = id.to_owned();
                        let task = answers.spawn(async move {
                            (request_id, verdict.await.unwrap_or(Verdict::Deny))
                        });
                        approvals.insert(id.to_owned(), (request.clone(), task));
                    }
                    "result" => {
                        if cancel_asked.is_some() {
                            return Ok(Stop::Cancelled);
                        }
                        // RequestTrace reports length/max_tokens as incomplete
                        // once output recovery is exhausted. A broken stream is
                        // stream_error instead and must remain an RPC failure.
                        if matches!(frame["stop_reason"].as_str(), Some("max_tokens" | "length" | "incomplete")) {
                            return Ok(Stop::MaxTokens);
                        }
                        if frame["is_error"].as_bool().unwrap_or(false) {
                            let message = frame["error"].as_str().unwrap_or("The turn failed");
                            return Err(TurnError::Failed(anyhow::anyhow!("{message}")));
                        }
                        return Ok(Stop::EndTurn);
                    }
                    _ => {}
                }
            }
        }
    }
}

/// The SDK answer to a `can_use_tool` request. A session-wide allow adds a
/// session-only rule, so the same site, command or tool is not asked about
/// again until the session ends.
fn permission_response(request: &Value, verdict: Verdict) -> Value {
    let tool = request["tool_name"].as_str().unwrap_or("");
    let input = &request["input"];
    if verdict == Verdict::Deny {
        return json!({"behavior":"deny","message":"The user rejected this tool call."});
    }
    // Local and intranet fetches take an explicit scope instead of a rule.
    if tool == "WebFetchHttp" {
        let scope = if verdict == Verdict::Session {
            "http_session"
        } else {
            "http_once"
        };
        return json!({"behavior":"allow","httpScope":scope});
    }
    let mut response = json!({"behavior":"allow","updatedInput":input});
    if verdict == Verdict::Session {
        if let Some(rule) = session_rule(tool, input) {
            response["updatedPermissions"] = json!([{
                "type":"addRules","destination":"session","behavior":"allow","rules":[rule]
            }]);
        }
    }
    response
}

/// The rule a session-wide allow adds: the site for WebFetch, the exact
/// command for shells, otherwise the tool. Calls that a rule cannot describe
/// exactly, Python, Node and file edits are allowed once.
fn session_rule(tool: &str, input: &Value) -> Option<Value> {
    match tool {
        "WebFetch" => {
            let url = input["url"].as_str()?;
            let rest = url.split_once("://")?.1;
            let authority = rest.split(['/', '?', '#']).next()?;
            let host = authority.rsplit('@').next()?;
            let host = host.split(':').next()?.to_ascii_lowercase();
            (!host.is_empty())
                .then(|| json!({"toolName":"WebFetch","ruleContent":format!("domain:{host}")}))
        }
        // dcl matches shell allow rules only against simple commands (no
        // pipes, redirects, substitutions or several commands), and `*` and
        // backslashes have pattern meanings, so other commands are allowed once.
        "Bash" | "PowerShell" | "Monitor" => {
            let command = input["command"].as_str()?.trim();
            let complex = command.chars().any(|c| {
                matches!(
                    c,
                    ';' | '&' | '|' | '`' | '$' | '<' | '>' | '\n' | '\r' | '(' | ')' | '*' | '\\'
                )
            });
            (!command.is_empty() && !complex)
                .then(|| json!({"toolName":tool,"ruleContent":command}))
        }
        // Allowing Python or Node for the session would allow any code. An
        // allow rule for a file tool would also cover protected paths (`.git`,
        // shell profiles), which must keep asking; ordinary edits do not ask
        // in auto mode anyway.
        "Python" | "Node" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "ApplyPatch" | "" => {
            None
        }
        _ if tool.contains(['(', ')']) => None,
        _ => Some(json!({"toolName":tool})),
    }
}

async fn interrupt(stdin: &mut ChildStdin) -> Result<()> {
    let request = json!({"type":"control_request","request_id":"headless-cancel","request":{"subtype":"interrupt"}});
    write_frame(stdin, &request).await
}

fn user_frame(content: Value, goal: Option<GoalTurn>) -> Value {
    let mut frame = json!({"type":"user","message":{"role":"user","content":content}});
    if let Some(goal) = goal {
        frame["goal"] = json!(goal.as_str());
    }
    frame
}

async fn write_frame(stdin: &mut ChildStdin, frame: &Value) -> Result<()> {
    stdin.write_all(format!("{frame}\n").as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

/// The model `dcl -p` uses without `-m`, in `provider::model` form when it
/// comes from a configured provider.
pub fn configured_default(paths: &deepseek_code_core::runtime::RuntimePaths) -> Option<String> {
    use clap::Parser;
    let cli = crate::args::Cli::try_parse_from(["dcl"]).ok()?;
    let selection = crate::config::select(&cli, paths, None, None).ok()?;
    Some(qualified(Some(&selection.provider_id), selection.model))
}

/// `provider::model`, except for the temporary provider `dcl` builds from
/// flags or environment, which `-m` cannot name.
pub fn qualified(provider: Option<&str>, model: String) -> String {
    match provider {
        Some(provider) if !provider.is_empty() && provider != "cli-runtime" => {
            format!("{provider}::{model}")
        }
        _ => model,
    }
}

/// Every enabled text model of every enabled provider: `provider::model` id and display name.
fn model_catalog(providers: &[Provider], default_effort: Option<&str>) -> Vec<Model> {
    providers
        .iter()
        .filter(|provider| provider.enabled)
        .flat_map(|provider| {
            provider
                .models
                .iter()
                .filter(|model| model.enabled && model.accepts("text") != Some(false))
                .map(move |model| {
                    let name = if model.name.is_empty() {
                        &model.id
                    } else {
                        &model.name
                    };
                    let policy = EffortPolicy::new(provider, model);
                    Model {
                        id: format!("{}::{}", provider.id, model.id),
                        name: format!("{name} ({})", provider.name),
                        input: model.inputs(),
                        efforts: Some(
                            policy
                                .levels()
                                .into_iter()
                                .filter(|level| *level != "default")
                                .map(str::to_owned)
                                .collect(),
                        ),
                        default_effort: policy.resolve(default_effort).map(str::to_owned),
                    }
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_lists_enabled_text_models_of_enabled_providers() {
        let provider = |id: &str, enabled: bool| {
            serde_json::from_value(json!({
                "id": id, "name": id.to_uppercase(), "base_url":"http://127.0.0.1:1", "api_key":"",
                "api_format":"openai", "enabled":enabled, "models":[
                    {"id":"flash","name":"flash name","enabled":true,"input":["text","image"],"supports_web_search":false},
                    {"id":"plain","name":"plain","enabled":true,"input":["text"],"reasoning":false,"supports_web_search":false},
                    {"id":"one","name":"one","enabled":true,"input":["text"],"thinking_level_map":{"high":"high"},"supports_web_search":false},
                    {"id":"off","name":"off","enabled":false,"input":["text"],"supports_web_search":false},
                    {"id":"image","name":"image","enabled":true,"input":["image"],"supports_web_search":false}
                ]
            })).unwrap()
        };
        let catalog = model_catalog(
            &[provider("ds", true), provider("gone", false)],
            Some("medium"),
        );
        assert_eq!(catalog.len(), 3);
        // Each model offers its own efforts, and its nearest to the default.
        assert_eq!(catalog[1].efforts, Some(vec![]));
        assert_eq!(catalog[1].default_effort, None);
        assert_eq!(catalog[2].efforts, Some(vec!["high".into()]));
        assert_eq!(catalog[2].default_effort.as_deref(), Some("high"));
        assert_eq!(catalog[0].id, "ds::flash");
        assert_eq!(catalog[0].name, "flash name (DS)");
        assert_eq!(catalog[0].input, Some(vec!["text".into(), "image".into()]));
    }

    #[test]
    fn temporary_providers_are_not_named_in_model_ids() {
        assert_eq!(qualified(Some("ds"), "flash".into()), "ds::flash");
        assert_eq!(
            qualified(Some("cli-runtime"), "deepseek-flash".into()),
            "deepseek-flash"
        );
        assert_eq!(qualified(None, "sonnet".into()), "sonnet");
    }

    #[test]
    fn session_allows_add_a_session_rule_for_the_same_kind_of_call() {
        let request = |tool: &str, input: Value| json!({"tool_name":tool,"input":input});
        let rules = |response: Value| response["updatedPermissions"][0]["rules"][0].clone();
        let fetch = request(
            "WebFetch",
            json!({"url":"https://user@Docs.Example.com:8443/a?b#c","prompt":"p"}),
        );
        let session = permission_response(&fetch, Verdict::Session);
        assert_eq!(session["behavior"], "allow");
        assert_eq!(session["updatedInput"], fetch["input"]);
        assert_eq!(session["updatedPermissions"][0]["destination"], "session");
        assert_eq!(
            rules(session),
            json!({"toolName":"WebFetch","ruleContent":"domain:docs.example.com"})
        );
        // A one-time allow adds nothing; a denial denies.
        assert!(permission_response(&fetch, Verdict::Once)
            .get("updatedPermissions")
            .is_none());
        assert_eq!(
            permission_response(&fetch, Verdict::Deny)["behavior"],
            "deny"
        );

        let bash = request("Bash", json!({"command":"cargo test -p x"}));
        assert_eq!(
            rules(permission_response(&bash, Verdict::Session)),
            json!({"toolName":"Bash","ruleContent":"cargo test -p x"})
        );
        // Commands a rule would not match or would widen, and Python, are
        // allowed once only.
        for input in [
            request("Bash", json!({"command":"rm -rf build/*"})),
            request("Bash", json!({"command":"echo a\\b"})),
            request("Bash", json!({"command":"echo ran >> log.txt"})),
            request("Bash", json!({"command":"ls | wc -l"})),
            request("Python", json!({"code":"print(1)"})),
            request("Node", json!({"code":"console.log(1)"})),
        ] {
            let response = permission_response(&input, Verdict::Session);
            assert_eq!(response["behavior"], "allow");
            assert!(response.get("updatedPermissions").is_none(), "{response}");
        }
        let write = request("Write", json!({"file_path":"a.txt","content":"x"}));
        assert!(permission_response(&write, Verdict::Session)
            .get("updatedPermissions")
            .is_none());
        let mcp = request("mcp__db__query", json!({"sql":"select 1"}));
        assert_eq!(
            rules(permission_response(&mcp, Verdict::Session)),
            json!({"toolName":"mcp__db__query"})
        );

        // Local fetches carry an explicit scope and nothing else.
        let local = request("WebFetchHttp", json!({"url":"http://127.0.0.1/"}));
        assert_eq!(
            permission_response(&local, Verdict::Once),
            json!({"behavior":"allow","httpScope":"http_once"})
        );
        assert_eq!(
            permission_response(&local, Verdict::Session),
            json!({"behavior":"allow","httpScope":"http_session"})
        );
    }
}
