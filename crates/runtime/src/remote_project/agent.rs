//! The remote end. `dcl remote-agent` is a relay between the SSH session and a
//! detached agent process, so a dropped connection stops neither the agent nor
//! the commands it runs. The agent serves every local dcl of this user through
//! a private socket and ends by itself when it has had nothing to do.
use super::compact::{self, Streamed};
use super::protocol::{Call, Event, Request, Work, READY};
use crate::native_engine::tool_loop::RemoteSession;
use anyhow::{Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::mpsc,
};

const IDLE: Duration = Duration::from_secs(30 * 60);
/// Work of a client that never comes back is stopped after this long. It must
/// outlast a computer that sleeps over night.
const ABANDONED: Duration = Duration::from_secs(24 * 3600);
/// Frames waiting for one connection. Output is read again from the log when
/// the queue is full, so a slow link never grows the agent's memory.
const QUEUE: usize = 64;

fn home() -> Result<PathBuf> {
    dirs::home_dir().context("The remote user has no home directory")
}

pub(super) fn view(root: PathBuf, name: &str, root_id: String, path: String, query: &str) -> Result<Value> {
    use crate::{services::workspace_files as files, worktree::changes};
    match name {
        "changes" => return Ok(json!(changes::summary(&root)?)),
        "change" => return Ok(json!(changes::diff(&root, &path)?)),
        _ => {}
    }
    let title = root.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let file = files::FileRef { root_id: root_id.clone(), relative_path: path };
    let roots = [files::Root { root_id, name: title, path: root }];
    match name {
        "tree" => files::tree(&roots, &file),
        "read" => files::read(&roots, &file),
        "diff" => Ok(json!(files::diff(&roots, &file)?)),
        // It ends by itself after five seconds.
        "search" => files::search(&roots, query, &Default::default()),
        _ => anyhow::bail!("Unknown view {name}"),
    }
}

static CAN_SERVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this program can act as the agent when it is copied to a host.
/// Desktop shares the engine but not the command.
pub(super) fn can_serve() -> bool {
    CAN_SERVE.load(Ordering::Relaxed)
}

static SOURCE: std::sync::OnceLock<&str> = std::sync::OnceLock::new();

/// Stands for the source this program was built from, when that is known.
pub(super) fn source() -> Option<&'static str> {
    SOURCE.get().copied()
}

/// Handles `dcl remote-agent [--serve]` before the CLI parses its arguments.
/// `source` is equal for two builds exactly when their source is.
pub fn run_from_args(source: Option<&'static str>) -> Option<std::process::ExitCode> {
    if let Some(source) = source {
        let _ = SOURCE.set(source);
    }
    CAN_SERVE.store(true, Ordering::Relaxed);
    let mut args = std::env::args_os().skip(1);
    if args.next()? != "remote-agent" {
        return None;
    }
    let option = args.next();
    if option.as_ref().is_some_and(|arg| arg == "--check") {
        println!("{READY}");
        return Some(std::process::ExitCode::SUCCESS);
    }
    let serve = option.is_some_and(|arg| arg == "--serve");
    let run = || -> Result<()> {
        let executable = std::env::current_exe()?;
        let directory = directory(&executable)?;
        let mut socket = directory.join("agent.sock");
        // Both roles have a dedicated process. Before starting any threads we
        // can use a relative address without moving the socket out of its private
        // build directory or depending on a fixed platform-specific path limit.
        if std::os::unix::net::SocketAddr::from_pathname(&socket).is_err() {
            std::env::set_current_dir(&directory).context("Entering the agent directory")?;
            socket = PathBuf::from("agent.sock");
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .thread_stack_size(16 * 1024 * 1024)
            .enable_all()
            .build()?;
        let result = runtime.block_on(async {
            if serve {
                agent(&directory, &socket).await
            } else {
                relay(&executable, &directory, &socket).await
            }
        });
        // A blocked read of the standard input must not keep the process.
        runtime.shutdown_background();
        result
    };
    Some(match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            std::process::ExitCode::FAILURE
        }
    })
}

/// The directory of this build, so an update never talks to an older agent.
fn directory(executable: &Path) -> Result<PathBuf> {
    let base = home()?.join(".deepseek-code/remote-agent");
    let own = executable.parent().context("Agent directory")?;
    if own.parent().is_some_and(|parent| parent.canonicalize().ok() == base.canonicalize().ok()) {
        return Ok(own.to_path_buf());
    }
    // An installed dcl: its file identity stands for the build.
    use std::os::unix::fs::MetadataExt;
    let meta = executable.metadata()?;
    let directory = base.join(format!("installed-{:x}-{:x}", meta.ino(), meta.mtime()));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&directory)?;
    Ok(directory)
}

async fn relay(executable: &Path, directory: &Path, socket: &Path) -> Result<()> {
    let stream = match UnixStream::connect(socket).await {
        Ok(stream) => stream,
        Err(_) => {
            let log = std::fs::File::create(directory.join("agent.log"))?;
            let mut command = std::process::Command::new(executable);
            command
                .args(["remote-agent", "--serve"])
                .current_dir("/")
                .stdin(Stdio::null())
                .stdout(log.try_clone()?)
                .stderr(log);
            // SAFETY: setsid is async-signal-safe and takes no arguments. The
            // agent must not share the session that ends with the connection.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = command.spawn().context("Starting the remote agent")?;
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                if let Ok(stream) = UnixStream::connect(socket).await {
                    break stream;
                }
                // A second starter exits at once and leaves the first one.
                let ended = child.try_wait()?.is_some_and(|status| !status.success());
                if ended || Instant::now() >= deadline {
                    let log = std::fs::read_to_string(directory.join("agent.log"));
                    anyhow::bail!(
                        "The remote agent did not start: {}",
                        log.unwrap_or_default().trim()
                    );
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    let (mut from_agent, mut to_agent) = stream.into_split();
    let mut output = tokio::io::stdout();
    output.write_all(format!("{READY}\n").as_bytes()).await?;
    output.flush().await?;
    let mut input = tokio::io::stdin();
    // Either end closing ends the relay.
    tokio::select! {
        _ = tokio::io::copy(&mut input, &mut to_agent) => {}
        _ = tokio::io::copy(&mut from_agent, &mut output) => {}
    }
    Ok(())
}

struct Client {
    connection: Option<(u64, mpsc::Sender<String>)>,
    seen: Instant,
}

struct Running {
    client: String,
    /// Bytes of each stream the client has confirmed or been sent.
    sent: Arc<[AtomicU64; 2]>,
    task: tokio::task::AbortHandle,
    /// What was sent of each stream, when the client takes compact results.
    streamed: Option<Arc<Mutex<[Streamed; 2]>>>,
    result: Option<Result<Value, String>>,
}

#[derive(Default)]
struct Registry {
    clients: HashMap<String, Client>,
    calls: HashMap<String, Running>,
}

struct Agent {
    instance: String,
    data: PathBuf,
    home: String,
    registry: Mutex<Registry>,
    sessions: tokio::sync::Mutex<HashMap<(String, String), Arc<RemoteSession>>>,
    connections: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

async fn agent(directory: &Path, socket: &Path) -> Result<()> {
    let lease = std::fs::File::create(directory.join("agent.lock"))?;
    if lease.try_lock().is_err() {
        // Another relay started the agent at the same moment.
        return Ok(());
    }
    let data = home()?.join(".deepseek-code/remote-agent/data");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&data)?;
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700))?;
    std::env::set_var(crate::runtime::DATA_DIR_ENV, &data);
    // The login that started this process says nothing about later commands.
    for name in ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY", "DC_REMOTE_AGENT"] {
        std::env::remove_var(name);
    }
    let _ = crate::config::OrchestrationConfig::init_global();
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket).context("Opening the agent socket")?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    let agent = Arc::new(Agent {
        instance: uuid::Uuid::new_v4().to_string(),
        data,
        home: home()?.to_string_lossy().into_owned(),
        registry: Default::default(),
        sessions: Default::default(),
        connections: Default::default(),
    });
    let mut idle_since = Instant::now();
    let mut check = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let agent = agent.clone();
                tokio::spawn(async move {
                    if let Err(error) = agent.serve(stream).await {
                        eprintln!("connection: {error:#}");
                    }
                });
            }
            _ = check.tick() => {
                if agent.busy() {
                    idle_since = Instant::now();
                } else if idle_since.elapsed() >= IDLE {
                    let _ = std::fs::remove_file(socket);
                    return Ok(());
                }
            }
        }
    }
}

impl Agent {
    /// Also stops and forgets the work of clients that are gone for good.
    fn busy(&self) -> bool {
        let mut registry = lock(&self.registry);
        let Registry { clients, calls } = &mut *registry;
        clients.retain(|_, client| {
            client.connection.is_some() || client.seen.elapsed() < ABANDONED
        });
        calls.retain(|_, call| {
            let kept = clients.contains_key(&call.client);
            if !kept {
                call.task.abort();
            }
            kept
        });
        clients.values().any(|client| client.connection.is_some())
            || calls.values().any(|call| call.result.is_none())
    }

    async fn serve(self: Arc<Self>, stream: UnixStream) -> Result<()> {
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let Some(first) = lines.next_line().await? else {
            return Ok(());
        };
        let Request::Hello { client } = serde_json::from_str(&first)? else {
            anyhow::bail!("The first frame must introduce the client");
        };
        let number = self.connections.fetch_add(1, Ordering::Relaxed);
        let (frames, mut queue) = mpsc::channel::<String>(QUEUE);
        frames
            .send(serde_json::to_string(&Event::Hello {
                instance: self.instance.clone(),
                home: self.home.clone(),
            })?)
            .await?;
        lock(&self.registry).clients.insert(
            client.clone(),
            Client { connection: Some((number, frames)), seen: Instant::now() },
        );
        let writer = tokio::spawn(async move {
            while let Some(mut frame) = queue.recv().await {
                frame.push('\n');
                if write.write_all(frame.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let result = async {
            while let Some(line) = lines.next_line().await? {
                self.clone().accept(&client, serde_json::from_str(&line)?);
            }
            anyhow::Ok(())
        }
        .await;
        {
            let mut registry = lock(&self.registry);
            if let Some(known) = registry.clients.get_mut(&client) {
                // A newer connection of the same client may already be open.
                if known.connection.as_ref().is_some_and(|(open, _)| *open == number) {
                    known.connection = None;
                    known.seen = Instant::now();
                }
            }
        }
        writer.abort();
        result
    }

    fn accept(self: Arc<Self>, client: &str, request: Request) {
        match request {
            Request::Hello { .. } => {}
            Request::Ack { id } => {
                lock(&self.registry).calls.remove(&id);
            }
            Request::Cancel { id } => {
                let mut registry = lock(&self.registry);
                if let Some(call) = registry.calls.remove(&id) {
                    call.task.abort();
                }
                // Confirmed also for an unknown call. If the queue is full, the
                // client asks again on its next connection.
                let frames = registry.clients.get(client).and_then(|c| c.connection.as_ref());
                let event =
                    Event::Done { id, result: Err("Stopped".to_owned()), omitted: Default::default() };
                if let (Some((_, frames)), Ok(frame)) = (frames, serde_json::to_string(&event)) {
                    let _ = frames.try_send(frame);
                }
            }
            Request::Call(call) => {
                let id = call.id.clone();
                let mut registry = lock(&self.registry);
                if let Some(known) = registry.calls.get(&id) {
                    // Send again what the client did not get.
                    for (sent, received) in known.sent.iter().zip(call.received) {
                        sent.store(received, Ordering::Release);
                    }
                    if known.result.is_some() {
                        drop(registry);
                        tokio::spawn(async move { self.deliver(&id).await });
                    }
                    return;
                }
                let sent = Arc::new(call.received.map(AtomicU64::new));
                // The task cannot finish before it is registered: its result
                // needs the lock held here.
                let streamed = call.compact.then(Arc::default);
                let task = tokio::spawn(self.clone().run(*call, sent.clone(), streamed.clone()))
                    .abort_handle();
                registry.calls.insert(
                    id,
                    Running { client: client.to_owned(), sent, task, streamed, result: None },
                );
            }
        }
    }

    fn connection(&self, id: &str) -> Option<mpsc::Sender<String>> {
        let registry = lock(&self.registry);
        let client = registry.clients.get(&registry.calls.get(id)?.client)?;
        client.connection.as_ref().map(|(_, frames)| frames.clone())
    }

    async fn deliver(&self, id: &str) {
        let Some(frames) = self.connection(id) else {
            return;
        };
        let result = lock(&self.registry).calls.get(id).and_then(|call| {
            // A client that connected again has set `sent` to what it has.
            let sent = [0, 1].map(|stream: usize| call.sent[stream].load(Ordering::Acquire));
            Some((call.result.clone()?, call.streamed.clone(), sent))
        });
        if let Some((mut result, streamed, sent)) = result {
            let omitted = streamed
                .map(|streamed| compact::pack(&mut result, &lock(&streamed), sent))
                .unwrap_or_default();
            let event = Event::Done { id: id.to_owned(), result, omitted };
            if let Ok(frame) = serde_json::to_string(&event) {
                // A failed send is repeated when the client connects again.
                let _ = frames.send(frame).await;
            }
        }
    }

    async fn run(
        self: Arc<Self>,
        mut call: Call,
        sent: Arc<[AtomicU64; 2]>,
        streamed: Option<Arc<Mutex<[Streamed; 2]>>>,
    ) {
        let id = call.id.clone();
        let known = std::mem::take(&mut call.known);
        let result = Box::pin(self.execute(call, sent, streamed))
            .await
            .map(|value| if known.is_empty() { value } else { compact::omit_known(value, &known) })
            .map_err(|error| error.to_string());
        if let Some(running) = lock(&self.registry).calls.get_mut(&id) {
            running.result = Some(result);
        }
        self.deliver(&id).await;
    }

    async fn execute(
        self: &Arc<Self>,
        call: Call,
        sent: Arc<[AtomicU64; 2]>,
        streamed: Option<Arc<Mutex<[Streamed; 2]>>>,
    ) -> Result<Value> {
        let root = Path::new(&call.root)
            .canonicalize()
            .with_context(|| format!("The remote folder {} is not available", call.root))?;
        anyhow::ensure!(root.is_dir(), "{} is not a folder", root.display());
        match call.work {
            Work::Folders => tokio::task::spawn_blocking(move || folders(&root)).await?,
            Work::Files => {
                tokio::task::spawn_blocking(move || {
                    Ok(crate::services::project_files::listed(&root))
                })
                .await?
            }
            Work::Mentions { paths, limit } => {
                tokio::task::spawn_blocking(move || {
                    Ok(json!(crate::services::project_files::attach_here(&root, &paths, limit)))
                })
                .await?
            }
            Work::View { name, root_id, path, query } => {
                tokio::task::spawn_blocking(move || {
                    view(root, &name, root_id, path, &query)
                })
                .await?
            }
            Work::Diff { staged } => {
                Ok(json!(crate::services::worktree_diff::snapshot(&root, staged).await?))
            }
            Work::Context => {
                tokio::task::spawn_blocking(move || {
                    Ok(serde_json::to_value(super::context::collect(&root)?)?)
                })
                .await?
            }
            Work::Tool { name, input, mode, approved, full_access } => {
                let session = self.session(&call.session, &root).await?;
                let relay = crate::tools::background_shell::Relay {
                    sent,
                    send: {
                        let agent = self.clone();
                        let id = call.id.clone();
                        Arc::new(move |stream, at, data: &[u8]| {
                            let text = streamed
                                .as_ref()
                                .and_then(|_| std::str::from_utf8(data).ok())
                                .map(str::to_owned);
                            let event = Event::Output {
                                id: id.clone(),
                                stream,
                                at,
                                text: text.is_some(),
                                data: text.unwrap_or_else(|| {
                                    base64::engine::general_purpose::STANDARD.encode(data)
                                }),
                            };
                            let Ok(frame) = serde_json::to_string(&event) else {
                                return false;
                            };
                            let sent = agent
                                .connection(&id)
                                .is_some_and(|frames| frames.try_send(frame).is_ok());
                            if let Some(streamed) = streamed.as_ref().filter(|_| sent) {
                                lock(streamed)[stream].add(at, data);
                            }
                            sent
                        })
                    },
                };
                let run = session.run(&call.id, &name, &input, &mode, approved, relay);
                crate::permissions::with_full_access(full_access, run).await
            }
        }
    }

    async fn session(&self, session: &str, root: &Path) -> Result<Arc<RemoteSession>> {
        let root = root.to_string_lossy().into_owned();
        let key = (session.to_owned(), root.clone());
        let mut sessions = self.sessions.lock().await;
        if let Some(known) = sessions.get(&key) {
            return Ok(known.clone());
        }
        let opened = Arc::new(RemoteSession::open(&self.data, session, root)?);
        sessions.insert(key, opened.clone());
        Ok(opened)
    }
}

fn folders(root: &Path) -> Result<Value> {
    let mut names: Vec<String> = std::fs::read_dir(root)
        .with_context(|| format!("Listing {}", root.display()))?
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort_by_key(|name| (name.starts_with('.'), name.to_lowercase()));
    Ok(json!({"path": root, "folders": names}))
}
