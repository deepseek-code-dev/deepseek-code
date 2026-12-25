//! The local end: one connection per host and process. It starts the agent
//! (copying it first when the host does not have this build), sends calls and
//! connects again after a failure. A call is identified by its ID, so a
//! repeated send attaches to the running call and never runs it twice.
use super::{
    compact::{self, Known, Reply},
    protocol::{Call, Event, Request, Work, READY},
    Project,
};
use crate::hidden_window::HideWindow as _;
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    io::Write as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot, Notify},
};

/// A different build for the host, such as one for another architecture.
const BINARY_ENV: &str = "DEEPSEEK_CODE_REMOTE_BINARY";
const START_TIMEOUT: Duration = Duration::from_secs(45);
/// A call that never reached the host fails after this long without one.
const UNSENT_LIMIT: Duration = Duration::from_secs(60);
/// How long a lost connection is opened again only to stop a call.
const CANCEL_LIMIT: Duration = Duration::from_secs(10 * 60);

struct Pending {
    call: Call,
    /// Written to a connection at least once: it may be running.
    sent: bool,
    since: Instant,
    reply: oneshot::Sender<Reply>,
    logs: Option<Logs>,
}

/// Where the output of a running command goes.
struct Logs {
    files: [std::fs::File; 2],
    /// Whether the result needs the output too; the files must be readable.
    restore: bool,
}

impl Logs {
    fn text(&mut self, stream: usize) -> Result<String> {
        use std::io::{Read as _, Seek as _};
        let file = &mut self.files[stream];
        let mut text = String::new();
        file.rewind()?;
        file.read_to_string(&mut text).context("Reading the log of a remote command")?;
        Ok(text)
    }
}

#[derive(Default)]
struct State {
    pending: HashMap<String, Pending>,
    /// Calls to stop, until the agent confirms it: a connection can fail
    /// before it delivers the request.
    cancelled: HashMap<String, Instant>,
    instance: Option<String>,
    home: Option<String>,
}

struct Client {
    data_dir: PathBuf,
    target: String,
    id: String,
    state: Mutex<State>,
    wake: Notify,
    outbox: mpsc::UnboundedSender<Request>,
}

static CLIENTS: LazyLock<Mutex<HashMap<(PathBuf, String), Arc<Client>>>> =
    LazyLock::new(Default::default);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn client(data_dir: &Path, target: &str) -> Arc<Client> {
    let mut clients = lock(&CLIENTS);
    let key = (data_dir.to_path_buf(), target.to_owned());
    if let Some(client) = clients.get(&key).filter(|client| !client.outbox.is_closed()) {
        return client.clone();
    }
    let (outbox, requests) = mpsc::unbounded_channel();
    let client = Arc::new(Client {
        data_dir: data_dir.to_path_buf(),
        target: target.to_owned(),
        id: uuid::Uuid::new_v4().to_string(),
        state: Default::default(),
        wake: Notify::new(),
        outbox,
    });
    tokio::spawn(drive(client.clone(), requests));
    clients.insert(key, client.clone());
    client
}

/// Stops the remote call when its local future is dropped, as an interrupted
/// turn or a stopped task does.
struct Cancel<'a> {
    client: &'a Client,
    id: String,
}

impl Drop for Cancel<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.client.state);
        if state.pending.remove(&self.id).is_some_and(|pending| pending.sent) {
            state.cancelled.insert(self.id.clone(), Instant::now());
            self.client.wake.notify_one();
        }
    }
}

/// Runs one call on the project's host and waits for its result.
pub(crate) async fn call(project: &Project, session: Option<&str>, work: Work) -> Result<Value> {
    let data_dir = crate::runtime::resolve_default_data_dir()?;
    request(&data_dir, &project.target, &project.root, session, work, None, Known::new()).await
}

/// Like `call`. The files receive stdout and stderr while the command runs and
/// must be readable, because the result does not repeat what they hold.
pub(crate) async fn call_shell(
    project: &Project,
    session: Option<&str>,
    work: Work,
    files: [std::fs::File; 2],
) -> Result<Value> {
    let data_dir = crate::runtime::resolve_default_data_dir()?;
    let logs = Some(Logs { files, restore: true });
    request(&data_dir, &project.target, &project.root, session, work, logs, Known::new()).await
}

/// Asks for something that seldom changes. The host sends only the parts that
/// differ from `saved`.
pub(super) async fn call_saved(project: &Project, work: Work, saved: Option<Value>) -> Result<Value> {
    let data_dir = crate::runtime::resolve_default_data_dir()?;
    let known = saved.as_ref().map(compact::known).unwrap_or_default();
    let value = request(&data_dir, &project.target, &project.root, None, work, None, known).await?;
    compact::restore_known(value, saved)
}

async fn request(
    data_dir: &Path,
    target: &str,
    root: &str,
    session: Option<&str>,
    work: Work,
    logs: Option<Logs>,
    known: Known,
) -> Result<Value> {
    let client = client(data_dir, target);
    let id = uuid::Uuid::new_v4().to_string();
    let (reply, result) = oneshot::channel();
    let call = Call {
        id: id.clone(),
        session: session.unwrap_or_default().to_owned(),
        root: root.to_owned(),
        work,
        received: [0; 2],
        compact: true,
        known,
    };
    lock(&client.state).pending.insert(
        id.clone(),
        Pending { call, sent: false, since: Instant::now(), reply, logs },
    );
    let _cancel = Cancel { client: &client, id };
    client.wake.notify_one();
    result
        .await
        .map_err(|_| anyhow!("The connection to {target} was closed"))?
        .map_err(|error| anyhow!(error))
}

fn fail(client: &Client, message: &str, which: impl Fn(&Pending) -> bool) {
    let mut state = lock(&client.state);
    let ids: Vec<_> = state
        .pending
        .iter()
        .filter(|(_, pending)| which(pending))
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        if let Some(pending) = state.pending.remove(&id) {
            let _ = pending.reply.send(Err(message.to_owned()));
        }
    }
}

/// Whether a connection is needed.
fn waiting(client: &Client) -> bool {
    let mut state = lock(&client.state);
    state.cancelled.retain(|_, since| since.elapsed() < CANCEL_LIMIT);
    !state.pending.is_empty() || !state.cancelled.is_empty()
}

async fn drive(client: Arc<Client>, mut requests: mpsc::UnboundedReceiver<Request>) {
    let mut delay = Duration::from_secs(1);
    loop {
        while !waiting(&client) {
            client.wake.notified().await;
            // Confirmations of an earlier connection have no use now.
            while requests.try_recv().is_ok() {}
        }
        let mut failure = match connect(&client).await {
            Ok(mut link) => {
                delay = Duration::from_secs(1);
                match serve(&client, &mut link, &mut requests).await {
                    Ok(()) => "The SSH connection closed".to_owned(),
                    Err(error) => format!("{error:#}"),
                }
            }
            Err(error) => {
                let message = format!("Cannot use the remote host {}: {error:#}", client.target);
                // Without an earlier connection this is a wrong host, login or
                // folder, not an interruption: report it at once.
                if lock(&client.state).instance.is_none() {
                    fail(&client, &message, |_| true);
                }
                message
            }
        };
        failure.push_str(". The call did not start on the remote host");
        fail(&client, &failure, |pending| {
            !pending.sent && pending.since.elapsed() >= UNSENT_LIMIT
        });
        if waiting(&client) {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(15));
        }
    }
}

struct Link {
    /// Killed when dropped, which ends the relay but not the agent.
    child: tokio::process::Child,
    input: tokio::process::ChildStdin,
    output: BufReader<tokio::process::ChildStdout>,
}

async fn send(link: &mut Link, request: &Request) -> Result<()> {
    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    link.input.write_all(&line).await?;
    link.input.flush().await?;
    Ok(())
}

async fn next_line(link: &mut Link, line: &mut Vec<u8>) -> Result<bool> {
    // `read_until` keeps what it read when the select below drops it.
    Ok(link.output.read_until(b'\n', line).await? > 0 && line.ends_with(b"\n"))
}

async fn connect(client: &Client) -> Result<Link> {
    let host = crate::tools::ssh::dev::Host::open(&client.data_dir, &client.target)?;
    let binary = Binary::find(&client.data_dir).await?;
    let mut link = match start(&host, &binary).await? {
        Started::Ready(link) => link,
        Started::Missing(platform) => {
            upload(&client.data_dir, &host, &binary, &platform).await?;
            match start(&host, &binary).await? {
                Started::Ready(link) => link,
                Started::Missing(_) => bail!("The agent is missing after it was copied"),
            }
        }
    };
    send(&mut link, &Request::Hello { client: client.id.clone() }).await?;
    let mut line = Vec::new();
    let hello = tokio::time::timeout(START_TIMEOUT, next_line(&mut link, &mut line)).await;
    ensure!(hello.is_ok_and(|read| read.unwrap_or(false)), "The agent did not answer");
    let Event::Hello { instance, home } = serde_json::from_slice(&line)? else {
        bail!("The agent sent an unexpected answer");
    };
    let restarted = {
        let mut state = lock(&client.state);
        state.home = Some(home);
        let previous = state.instance.replace(instance.clone());
        previous.is_some_and(|previous| previous != instance)
    };
    if restarted {
        fail(
            client,
            "The remote agent restarted while this call was running, so its outcome is unknown. Check the actual state on the remote host before you repeat it.",
            |pending| pending.sent,
        );
    }
    Ok(link)
}

/// Sends the calls that wait, then exchanges frames until the link fails.
async fn serve(
    client: &Client,
    link: &mut Link,
    requests: &mut mpsc::UnboundedReceiver<Request>,
) -> Result<()> {
    let mut attached = std::collections::HashSet::new();
    let mut stopping = std::collections::HashSet::new();
    let mut line = Vec::new();
    loop {
        let calls: Vec<Call> = lock(&client.state)
            .pending
            .values_mut()
            .filter(|pending| !attached.contains(&pending.call.id))
            .map(|pending| {
                pending.sent = true;
                pending.call.clone()
            })
            .collect();
        for call in calls {
            attached.insert(call.id.clone());
            send(link, &Request::Call(Box::new(call))).await?;
        }
        let cancelled: Vec<String> = lock(&client.state)
            .cancelled
            .keys()
            .filter(|id| !stopping.contains(*id))
            .cloned()
            .collect();
        for id in cancelled {
            stopping.insert(id.clone());
            send(link, &Request::Cancel { id }).await?;
        }
        tokio::select! {
            () = client.wake.notified() => {}
            request = requests.recv() => match request {
                Some(request) => send(link, &request).await?,
                None => return Ok(()),
            },
            read = next_line(link, &mut line) => {
                if !read? {
                    let _ = link.child.start_kill();
                    return Ok(());
                }
                let event = serde_json::from_slice(&line).context("Reading the agent's answer")?;
                line.clear();
                receive(client, event)?;
            }
        }
    }
}

fn receive(client: &Client, event: Event) -> Result<()> {
    match event {
        Event::Hello { .. } => {}
        Event::Output { id, stream, at, data, text } => {
            let data = if text {
                data.into_bytes()
            } else {
                base64::engine::general_purpose::STANDARD.decode(data)?
            };
            let mut state = lock(&client.state);
            if let Some(pending) = state.pending.get_mut(&id) {
                let received = pending.call.received.get_mut(stream).context("Unknown stream")?;
                // A reconnect can repeat bytes that had already arrived.
                let known = received.saturating_sub(at) as usize;
                if at <= *received && known < data.len() {
                    if let Some(logs) = &mut pending.logs {
                        logs.files[stream].write_all(&data[known..])?;
                    }
                    *received += (data.len() - known) as u64;
                }
            }
        }
        Event::Done { id, mut result, omitted } => {
            let pending = {
                let mut state = lock(&client.state);
                state.cancelled.remove(&id);
                state.pending.remove(&id)
            };
            let _ = client.outbox.send(Request::Ack { id });
            if let Some(mut pending) = pending {
                let restored = match &mut pending.logs {
                    // `complete_logs` must not see text that was left out.
                    Some(logs) if !logs.restore => Ok(()),
                    logs => compact::unpack(&mut result, &omitted, |stream| {
                        logs.as_mut().context("No log")?.text(stream)
                    }),
                };
                if let Err(error) = restored {
                    result = Err(format!("The command ended on the remote host, but its result is incomplete: {error:#}"));
                }
                if let Some(logs) = &mut pending.logs {
                    complete_logs(&mut logs.files, pending.call.received, &result);
                }
                let _ = pending.reply.send(result);
            }
        }
    }
    Ok(())
}

/// Output written while the connection was down can be missing from the logs
/// when the command ended before it came back. The result still has the text.
fn complete_logs(logs: &mut [std::fs::File; 2], received: [u64; 2], result: &Reply) {
    let parsed;
    let value = match result {
        Ok(value) => value,
        Err(text) => {
            parsed = serde_json::from_str(text).unwrap_or(Value::Null);
            &parsed
        }
    };
    for (stream, key) in ["stdout", "stderr"].into_iter().enumerate() {
        let text = value[key].as_str().unwrap_or_default();
        if (received[stream] as usize) < text.len() {
            use std::io::Seek as _;
            let log = &mut logs[stream];
            let written = log
                .set_len(0)
                .and_then(|()| log.rewind())
                .and_then(|()| log.write_all(text.as_bytes()));
            if let Err(error) = written {
                tracing::warn!(%error, "Completing the log of a remote command");
            }
        }
    }
}

/// The executable to run on the host.
struct Binary {
    path: PathBuf,
    sha256: String,
    /// What the executable was built from, or `None` when that is not known.
    source: Option<&'static str>,
}

impl Binary {
    /// The path is empty when this program cannot be copied; then only a dcl
    /// that is installed on the host can serve.
    async fn find(data_dir: &Path) -> Result<Self> {
        #[cfg(unix)]
        if std::env::var_os(BINARY_ENV).is_none() && !super::agent::can_serve() {
            return Ok(Self {
                path: PathBuf::new(),
                sha256: "0".repeat(64),
                source: None,
            });
        }
        #[cfg(unix)]
        let source = super::agent::source().filter(|_| std::env::var_os(BINARY_ENV).is_none());
        #[cfg(not(unix))]
        let source = None;
        let cache = data_dir.join("cache/remote-agent.json");
        tokio::task::spawn_blocking(move || {
            let path = match std::env::var_os(BINARY_ENV) {
                Some(path) => PathBuf::from(path),
                // The running file, even after an update replaced it.
                None if cfg!(target_os = "linux") => "/proc/self/exe".into(),
                None => std::env::current_exe()?,
            };
            let meta = path
                .metadata()
                .with_context(|| format!("Reading the agent {}", path.display()))?;
            let stamp = (
                path.canonicalize().unwrap_or_else(|_| path.clone()),
                meta.len(),
                meta.modified()?
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos()
                    .to_string(),
            );
            type Saved = ((PathBuf, u64, String), String);
            let saved = std::fs::read(&cache)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok());
            if let Some((_, sha256)) = saved.filter(|(known, _)| *known == stamp) {
                return Ok(Self {
                    path,
                    sha256,
                    source,
                });
            }
            use sha2::{Digest, Sha256};
            let mut digest = Sha256::new();
            std::io::copy(&mut std::fs::File::open(&path)?, &mut digest)?;
            let sha256 = format!("{:x}", digest.finalize());
            if let Some(parent) = cache.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&cache, serde_json::to_vec(&(stamp, &sha256))?)?;
            Ok(Self {
                path,
                sha256,
                source,
            })
        })
        .await?
    }

    /// Expanded by the remote shell, inside double quotes. Two builds of the same
    /// source differ in their bytes but serve alike, so they share a directory
    /// and only the first is copied. Otherwise the content names it.
    fn directory(&self) -> String {
        use sha2::{Digest, Sha256};
        let name = self
            .source
            .map(|source| format!("{:x}", Sha256::digest(source)));
        let name = name.as_deref().unwrap_or(&self.sha256);
        format!("$HOME/.deepseek-code/remote-agent/{}", &name[..16])
    }
}

/// Runs a POSIX script whatever the user's login shell is.
fn script(text: &str) -> String {
    format!("exec sh -c '{}'", text.replace('\'', r"'\''"))
}

enum Started {
    Ready(Link),
    Missing(String),
}

const MISSING: &str = "DEEPSEEK-CODE-REMOTE-AGENT MISSING ";

async fn start(host: &crate::tools::ssh::dev::Host, binary: &Binary) -> Result<Started> {
    // A login shell gives commands the PATH the user has after logging in. An
    // installed dcl that speaks this protocol saves the copy; older versions
    // reject the option without doing anything.
    let command = script(&format!(
        r#"d="{}"; if [ ! -x "$d/dcl" ]; then i=$("${{SHELL:-/bin/sh}}" -lc "command -v dcl" 2>/dev/null | tail -n 1); if [ -n "$i" ] && "$i" remote-agent --check </dev/null 2>/dev/null | grep -qx "{READY}"; then DC_REMOTE_AGENT=$i; else echo "{MISSING}$(uname -sm)"; exit 0; fi; else DC_REMOTE_AGENT=$d/dcl; fi; export DC_REMOTE_AGENT; exec "${{SHELL:-/bin/sh}}" -lc "exec \"\$DC_REMOTE_AGENT\" remote-agent""#,
        binary.directory()
    ));
    let mut child = host
        .command(&command)
        .await?
        .stdin(Stdio::piped())
        .spawn()
        .context("Starting the ssh client")?;
    let mut link = Link {
        input: child.stdin.take().context("SSH input")?,
        output: BufReader::new(child.stdout.take().context("SSH output")?),
        child,
    };
    let ready = tokio::time::timeout(START_TIMEOUT, async {
        let mut line = Vec::new();
        while next_line(&mut link, &mut line).await? {
            let text = String::from_utf8_lossy(&line).trim().to_owned();
            if text == READY {
                return Ok(Some(None));
            }
            if let Some(platform) = text.strip_prefix(MISSING.trim_end()) {
                return Ok(Some(Some(platform.trim().to_owned())));
            }
            line.clear();
        }
        anyhow::Ok(None)
    })
    .await
    .context("The agent did not start in time")??;
    match ready {
        Some(None) => {
            // An unread pipe would block a chatty relay.
            if let Some(mut errors) = link.child.stderr.take() {
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut errors, &mut tokio::io::sink()).await;
                });
            }
            Ok(Started::Ready(link))
        }
        Some(Some(platform)) => Ok(Started::Missing(platform)),
        None => {
            let mut text = String::new();
            if let Some(errors) = link.child.stderr.take() {
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    errors.take(16 * 1024).read_to_string(&mut text),
                )
                .await;
            }
            bail!("The agent could not start: {}", text.trim())
        }
    }
}

fn local_platform() -> String {
    let system = match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "Darwin",
        other => other,
    };
    let machine = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "arm64",
        (_, arch) => arch,
    };
    format!("{system} {machine}")
}

/// Bytes sent and the total while an agent is copied to a host.
static COPIED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// How far the copy of the agent is, or `None` when none is running.
pub fn copy_progress() -> Option<(u64, u64)> {
    let total = COPIED[1].load(Ordering::Acquire);
    (total > 0).then(|| (COPIED[0].load(Ordering::Acquire), total))
}

/// What is copied to a host, for the user who waits for it.
#[derive(Debug, Clone)]
pub struct CopyPlan {
    /// The program on this computer.
    pub program: PathBuf,
    /// Where the host keeps it, below the home directory there.
    pub path: String,
    pub platform: String,
}

static PLAN: Mutex<Option<CopyPlan>> = Mutex::new(None);

/// The copy that is prepared or running.
pub fn copy_plan() -> Option<CopyPlan> {
    lock(&PLAN).clone()
}

struct Copying;

impl Drop for Copying {
    fn drop(&mut self) {
        COPIED[1].store(0, Ordering::Release);
        *lock(&PLAN) = None;
    }
}

/// Packs the program with the `xz` of this computer, which makes the copy a
/// third smaller than gzip. False when that is not possible.
fn pack_xz(path: &Path, to: &Path, wanted: impl Fn() -> std::io::Result<()>) -> Result<bool> {
    let Ok(mut child) = std::process::Command::new("xz")
        .hide_window()
        .args(["-6", "-T0", "--memlimit-compress=40%", "-c"])
        .stdin(std::fs::File::open(path)?)
        .stdout(std::fs::File::create(to)?)
        .stderr(Stdio::null())
        .spawn()
    else {
        return Ok(false);
    };
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if let Err(error) = wanted() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Runs a short command on the host and returns its output.
async fn run(
    host: &crate::tools::ssh::dev::Host,
    text: &str,
    input: Option<(tokio::fs::File, u64)>,
) -> Result<String> {
    let mut child = host
        .command(&script(text))
        .await?
        .stdin(Stdio::piped())
        .spawn()
        .context("Starting the ssh client")?;
    let mut pipe = child.stdin.take().context("SSH input")?;
    let write = async move {
        let Some((mut file, mut at)) = input else {
            return;
        };
        let mut chunk = vec![0; 32 * 1024];
        // A failed command closes the pipe; its own message says why.
        while let Ok(read @ 1..) = file.read(&mut chunk).await {
            if pipe.write_all(&chunk[..read]).await.is_err() {
                return;
            }
            at += read as u64;
            COPIED[0].store(at, Ordering::Release);
        }
        let _ = pipe.shutdown().await;
    };
    let (_, output) = tokio::join!(write, child.wait_with_output());
    let output = output?;
    ensure!(
        output.status.success(),
        "Copying the agent to the host failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Copies the agent through the login; the host downloads nothing. The packed
/// file grows on the host, so a copy that was cut off continues where it
/// stopped, also in a later run. Slow links make this the common case.
async fn upload(
    data_dir: &Path,
    host: &crate::tools::ssh::dev::Host,
    binary: &Binary,
    platform: &str,
) -> Result<()> {
    ensure!(
        !binary.path.as_os_str().is_empty(),
        "This host has no dcl that supports remote development. Install dcl {} there.",
        env!("CARGO_PKG_VERSION")
    );
    ensure!(
        std::env::var_os(BINARY_ENV).is_some() || platform == local_platform(),
        "The host is {platform} and this computer is {}. Install dcl {} on the host, or set {BINARY_ENV} to a dcl executable for it.",
        local_platform(),
        env!("CARGO_PKG_VERSION")
    );
    // The link to the running file says where that file is.
    let program = binary.path.canonicalize().unwrap_or_else(|_| binary.path.clone());
    let _copying = Copying;
    *lock(&PLAN) = Some(CopyPlan {
        program,
        path: format!("{}/dcl", binary.directory().replacen("$HOME/", "", 1)),
        platform: platform.to_owned(),
    });
    let tools = run(
        host,
        "command -v xz >/dev/null 2>&1 && echo HAS xz; exit 0",
        None,
    )
    .await?;
    let xz = tools.lines().any(|line| line == "HAS xz");
    let (path, base) = (
        binary.path.clone(),
        data_dir.join(format!("cache/remote-agent-{}", &binary.sha256[..16])),
    );
    // Exiting waits for a blocking step, so that step ends with this future.
    let waiting = Arc::new(());
    let waited = Arc::downgrade(&waiting);
    let (_lease, packed, total, part) = tokio::task::spawn_blocking(move || {
        let wanted = || match waited.strong_count() {
            0 => Err(std::io::Error::other("Cancelled")),
            _ => Ok(()),
        };
        // Two local processes must not append to the same remote file.
        let mut lease = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(base.with_extension("lock"))?;
        while let Err(error) = lease.try_lock() {
            match error {
                std::fs::TryLockError::WouldBlock => wanted()?,
                std::fs::TryLockError::Error(error) => return Err(error.into()),
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // Another computer can copy to the same host at the same time, so
        // each source continues only its own file there.
        let mut source = String::new();
        std::io::Read::read_to_string(&mut lease, &mut source)?;
        let source = match uuid::Uuid::parse_str(&source) {
            Ok(source) => source,
            Err(_) => {
                let source = uuid::Uuid::new_v4();
                lease.set_len(0)?;
                std::io::Write::write_all(&mut lease, source.to_string().as_bytes())?;
                source
            }
        };
        let part = base.with_extension("part");
        let mut packed = base.with_extension("xz");
        if xz && (packed.is_file() || pack_xz(&path, &part, wanted)?) {
            if !packed.is_file() {
                std::fs::File::open(&part)?.sync_all()?;
                std::fs::rename(part, &packed)?;
            }
            let total = packed.metadata()?.len();
            return Ok((lease, packed, total, format!("dcl-{source}.xz")));
        }
        packed.set_extension("gz");
        if !packed.is_file() {
            let mut packer = flate2::write::GzEncoder::new(
                std::fs::File::create(&part)?,
                flate2::Compression::best(),
            );
            let mut file = std::fs::File::open(path)?;
            let mut chunk = vec![0; 256 * 1024];
            while let read @ 1.. = std::io::Read::read(&mut file, &mut chunk)? {
                wanted()?;
                std::io::Write::write_all(&mut packer, &chunk[..read])?;
            }
            packer.finish()?.sync_all()?;
            std::fs::rename(part, &packed)?;
        }
        let total = packed.metadata()?.len();
        anyhow::Ok((lease, packed, total, format!("dcl-{source}.gz")))
    })
    .await??;
    drop(waiting);
    let directory = binary.directory();
    let unpack = if part.ends_with(".xz") { "xz" } else { "gzip" };
    let mut last = None;
    loop {
        let known = run(
            host,
            &format!(r#"umask 077; d="{directory}"; mkdir -p "$d" && if [ -x "$d/dcl" ]; then echo "SIZE done"; else touch "$d/{part}" && echo "SIZE $(wc -c <"$d/{part}")"; fi"#),
            None,
        )
        .await?;
        let size = known
            .lines()
            .find_map(|line| line.strip_prefix("SIZE "))
            .context("The host did not answer")?
            .trim();
        if size == "done" {
            break;
        }
        let at: u64 = size.parse().context("The host reported no size")?;
        if at >= total {
            break;
        }
        // Repeating is only useful while it makes progress.
        ensure!(last != Some(at), "Copying the agent to the host made no progress");
        last = Some(at);
        COPIED[0].store(at, Ordering::Release);
        COPIED[1].store(total, Ordering::Release);
        let mut file = tokio::fs::File::open(&packed).await?;
        file.seek(std::io::SeekFrom::Start(at)).await?;
        let sent = run(host, &format!(r#"cat >>"{directory}/{part}""#), Some((file, at))).await;
        if let Err(error) = sent {
            tracing::warn!(%error, "Copying the agent was interrupted");
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
    // `mv` makes the file appear whole, so a parallel start never runs half.
    let finished = run(
        host,
        &format!(
            r#"d="{directory}"; [ -x "$d/dcl" ] && {{ rm -f "$d/{part}"; exit 0; }}; t="$d/unpacked.$$"; {unpack} -dc "$d/{part}" >"$t" && s=$( (sha256sum "$t" 2>/dev/null || shasum -a 256 "$t") | cut -c1-64) && [ "$s" = "{}" ] && chmod 700 "$t" && mv "$t" "$d/dcl"; r=$?; rm -f "$t" "$d/{part}"; [ $r = 0 ] || echo "The copied file is damaged; try again" >&2; exit $r"#,
            binary.sha256
        ),
        None,
    )
    .await;
    if finished.is_ok() {
        let _ = std::fs::remove_file(&packed);
    }
    finished.map(drop)
}

/// Connects to a host, installing the agent when needed; returns the home
/// directory there.
pub async fn prepare(data_dir: &Path, target: &str) -> Result<String> {
    browse(data_dir, target, "/").await?;
    lock(&client(data_dir, target).state)
        .home
        .clone()
        .context("The agent reported no home directory")
}

/// One folder on the host and what it contains.
#[derive(Debug, Clone, Deserialize)]
pub struct Folder {
    /// The canonical absolute path.
    pub path: String,
    /// Names of its folders, sorted.
    pub folders: Vec<String>,
}

pub async fn browse(data_dir: &Path, target: &str, folder: &str) -> Result<Folder> {
    let value = request(data_dir, target, folder, None, Work::Folders, None, Known::new()).await?;
    Ok(serde_json::from_value(value)?)
}

/// Asks the host of a remote project for what a panel shows. `name` is an
/// operation of `workspace_files` (`tree`, `read`, `diff`, `search`), or
/// `changes` and `change` for the Git panel.
pub async fn view(
    workspace: &Path,
    name: &str,
    root_id: &str,
    path: &str,
    query: &str,
) -> Result<Value> {
    let project = Project::of(workspace).context("Not a remote project")?;
    let work = Work::View {
        name: name.into(),
        root_id: root_id.into(),
        path: path.into(),
        query: query.into(),
    };
    call(&project, None, work).await
}

/// The key fingerprints of a host that was never logged in to; `None` when
/// the host is known.
pub async fn unknown_host_key(data_dir: &Path, target: &str) -> Result<Option<String>> {
    crate::tools::ssh::dev::unknown_key(data_dir, target).await
}

/// The login shell of the remote folder, to run in a terminal of this computer.
pub(crate) async fn shell(project: &Project) -> Result<std::process::Command> {
    let data_dir = project.local.ancestors().nth(3).context("Remote project record")?;
    crate::tools::ssh::dev::Host::open(data_dir, &project.target)?
        .shell(&project.root)
        .await
}

/// Runs a command the user typed. `None` when the workspace is local.
pub async fn user_command(
    workspace: &Path,
    session: &str,
    command: &str,
    logs: [std::fs::File; 2],
) -> Option<Result<Option<i32>>> {
    let project = Project::of(workspace)?;
    let work = Work::Tool {
        name: "Bash".into(),
        input: serde_json::json!({ "command": command }),
        mode: crate::services::session_permission_mode::name(
            crate::permissions::PermissionMode::BypassPermissions,
        )
        .into(),
        approved: true,
        full_access: crate::permissions::full_access(),
    };
    let run = async {
        let data_dir = crate::runtime::resolve_default_data_dir()?;
        // Only the exit code of the result is used.
        let logs = Some(Logs { files: logs, restore: false });
        request(&data_dir, &project.target, &project.root, Some(session), work, logs, Known::new())
            .await
    };
    Some(match run.await {
        Ok(value) => Ok(value["exit_code"].as_i64().map(|code| code as i32)),
        // A command that failed reports its result as text.
        Err(error) => match serde_json::from_str::<Value>(&error.to_string()) {
            Ok(value) if value["exit_code"].is_i64() => {
                Ok(value["exit_code"].as_i64().map(|code| code as i32))
            }
            _ => Err(error),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_of_one_source_share_the_copy_on_the_host() {
        let binary = |content: &str, source| {
            Binary {
                path: PathBuf::new(),
                sha256: content.repeat(32),
                source,
            }
            .directory()
        };
        assert_eq!(binary("a1", Some("one")), binary("b2", Some("one")));
        assert_ne!(binary("a1", Some("one")), binary("a1", Some("two")));
        // Without a known source only the same file is the same program.
        assert_ne!(binary("a1", None), binary("b2", None));
        assert!(binary("a1", None).ends_with("/a1a1a1a1a1a1a1a1"));
    }
}
