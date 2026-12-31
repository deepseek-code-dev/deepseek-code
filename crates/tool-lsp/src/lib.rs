//! Bounded, reusable LSP stdio sessions shared by CLI and Desktop.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock, Weak,
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};

mod health;
#[cfg(test)]
mod lifecycle_tests;
mod limits;
mod output;
mod process;
pub mod servers;
mod session;
mod stderr;
#[cfg(test)]
mod tests;
pub use session::{execute, project_summary};
#[cfg(test)]
use session::{execute_in, select_python_environment};

// Inputs crossing the runtime boundary have already passed host path policy.
fn resolve_path(path: &str, cwd: &str) -> Result<std::path::PathBuf> {
    Ok(std::path::Path::new(cwd).join(path))
}

#[derive(Debug)]
struct Disconnected;
impl std::fmt::Display for Disconnected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Language server closed stdout")
    }
}
impl std::error::Error for Disconnected {}

struct Server {
    child: tokio::process::Child,
    stderr: stderr::Stderr,
    _process_tree: crate::process::ProcessTree,
    writer: tokio::process::ChildStdin,
    reader: BufReader<tokio::process::ChildStdout>,
    state: ClientState,
    capabilities: Value,
    documents: HashMap<String, (u64, i64)>,
}

type Pool = HashMap<String, (Instant, Server)>;

// Active requests own the subprocess outside the idle pool. Store only a weak
// observation, so cancellation cannot strand a PID or keep a process alive.
struct Activity {
    root: std::path::PathBuf,
    command: String,
    pid: u32,
    indexing: Arc<AtomicBool>,
}

#[derive(Default)]
struct WorkspaceConfiguration {
    generation: u64,
    servers: Vec<Value>,
}
#[derive(Default)]
struct Runtime {
    limits: limits::Limits,
    active: std::sync::Mutex<Vec<Weak<Activity>>>,
    pool: tokio::sync::Mutex<Pool>,
    configurations: std::sync::Mutex<HashMap<String, WorkspaceConfiguration>>,
    recovery: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<u64>>>>,
}
fn runtime() -> &'static Arc<Runtime> {
    static RUNTIME: OnceLock<Arc<Runtime>> = OnceLock::new();
    // Tests share this pool; at the normal limit they would evict each other's
    // idle servers. Tests of the limits themselves make their own runtime.
    #[cfg(test)]
    return RUNTIME.get_or_init(|| {
        let mut runtime = Runtime::default();
        runtime.limits.max = 64;
        runtime.limits.slots = tokio::sync::Semaphore::new(64);
        Arc::new(runtime)
    });
    #[cfg(not(test))]
    RUNTIME.get_or_init(Default::default)
}
fn pool() -> &'static tokio::sync::Mutex<Pool> {
    &runtime().pool
}

pub fn validate_configuration(server: &Value) -> Result<()> {
    let fields = server
        .as_object()
        .context("LSP server configuration must be an object")?;
    for field in fields.keys() {
        if !matches!(
            field.as_str(),
            "name"
                | "command"
                | "args"
                | "extensionToLanguage"
                | "transport"
                | "env"
                | "initializationOptions"
                | "settings"
                | "workspaceFolder"
                | "startupTimeout"
                | "maxRestarts"
                | "shutdownTimeout"
                | "restartOnCrash"
        ) {
            bail!("Unknown LSP configuration field: {field}");
        }
    }
    if server["command"]
        .as_str()
        .is_none_or(|s| s.trim().is_empty())
    {
        bail!("LSP server configuration needs a command");
    }
    if !server["extensionToLanguage"]
        .as_object()
        .is_some_and(|entries| {
            !entries.is_empty()
                && entries.iter().all(|(extension, language)| {
                    extension.starts_with('.')
                        && extension.len() > 1
                        && !extension.contains(['/', '\\', ' '])
                        && language
                            .as_str()
                            .is_some_and(|language| !language.trim().is_empty())
                })
        })
    {
        bail!("LSP extensionToLanguage needs nonempty .extension to language mappings");
    }
    if server
        .get("transport")
        .is_some_and(|value| value.as_str() != Some("stdio"))
    {
        bail!("Only stdio LSP server transport is supported");
    }
    if server.get("args").is_some_and(|value| {
        !value.as_array().is_some_and(|args| {
            args.iter()
                .all(|arg| arg.as_str().is_some_and(|arg| !arg.is_empty()))
        })
    }) {
        bail!("LSP args must contain nonempty strings");
    }
    if server.get("env").is_some_and(|value| {
        !value
            .as_object()
            .is_some_and(|env| env.values().all(Value::is_string))
    }) {
        bail!("LSP env must contain strings");
    }
    if server
        .get("workspaceFolder")
        .is_some_and(|value| !value.is_string())
    {
        bail!("LSP workspaceFolder must be a string");
    }
    lifecycle_options(server)?;
    Ok(())
}

pub fn configure(workspace: &str, servers: Vec<Value>) -> Result<()> {
    configure_in(runtime(), workspace, servers)
}
fn configure_in(runtime: &Arc<Runtime>, workspace: &str, servers: Vec<Value>) -> Result<()> {
    for server in &servers {
        validate_configuration(server)?;
    }
    let workspace = std::path::Path::new(workspace)
        .canonicalize()?
        .to_string_lossy()
        .into_owned();
    let mut configurations = runtime
        .configurations
        .lock()
        .map_err(|_| anyhow::anyhow!("LSP configuration lock poisoned"))?;
    let current = configurations.entry(workspace.clone()).or_default();
    if current.servers == servers {
        return Ok(());
    }
    current.generation = current
        .generation
        .checked_add(1)
        .context("LSP configuration generation exhausted")?;
    current.servers = servers;
    runtime
        .recovery
        .lock()
        .map_err(|_| anyhow::anyhow!("LSP recovery lock poisoned"))?
        .retain(|key, _| !identity_workspace(key, &workspace));
    // This synchronous API never waits for the async pool. In-flight or busy
    // entries are rejected by their generation before reuse/recycling.
    if let Ok(mut pool) = runtime.pool.try_lock() {
        pool.retain(|key, _| !identity_workspace(key, &workspace));
    }
    Ok(())
}
fn identity_workspace(key: &str, workspace: &str) -> bool {
    serde_json::from_str::<Value>(key).is_ok_and(|identity| identity["root"] == workspace)
}
fn current_generation(runtime: &Runtime, key: &str) -> bool {
    let Ok(identity) = serde_json::from_str::<Value>(key) else {
        return false;
    };
    let Ok(configs) = runtime.configurations.lock() else {
        return false;
    };
    let generation = configs
        .get(identity["root"].as_str().unwrap_or(""))
        .map_or(0, |config| config.generation);
    identity["generation"].as_u64().unwrap_or(0) == generation
}

fn lifecycle_options(input: &Value) -> Result<(Option<Duration>, u64)> {
    for unsupported in ["restartOnCrash", "shutdownTimeout"] {
        if input.get(unsupported).is_some() {
            bail!("LSP {unsupported} is not implemented; remove this field from the configuration");
        }
    }
    let startup = input
        .get("startupTimeout")
        .map(|value| {
            value
                .as_u64()
                .filter(|value| *value > 0)
                .context("LSP startupTimeout must be a positive integer in milliseconds")
        })
        .transpose()?;
    let restarts = input
        .get("maxRestarts")
        .map(|value| {
            value
                .as_u64()
                .context("LSP maxRestarts must be a nonnegative integer")
        })
        .transpose()?
        .unwrap_or(3);
    let startup = startup.map(Duration::from_millis);
    if startup.is_some_and(|duration| tokio::time::Instant::now().checked_add(duration).is_none()) {
        bail!("LSP startupTimeout exceeds the platform clock range");
    }
    Ok((startup, restarts))
}

/// Display-only metadata; environment variables and initialization settings are
/// deliberately excluded because plugin configurations may contain credentials.
pub fn configured(workspace: &str) -> Result<Vec<Value>> {
    let root = std::path::Path::new(workspace)
        .canonicalize()?
        .to_string_lossy()
        .into_owned();
    let configs = runtime()
        .configurations
        .lock()
        .map_err(|_| anyhow::anyhow!("LSP configuration lock poisoned"))?;
    Ok(configs.get(&root).into_iter().flat_map(|config| &config.servers).map(|server|json!({"name":server["name"],"command":server["command"],"extensionToLanguage":server["extensionToLanguage"],"startupTimeout":server["startupTimeout"],"maxRestarts":server.get("maxRestarts").cloned().unwrap_or(json!(3))})).collect())
}

pub async fn status(workspace: &str) -> Result<Value> {
    let root = std::path::Path::new(workspace).canonicalize()?;
    let configured = configured(workspace)?;
    let mut active = Vec::new();
    let mut pool = pool().lock().await;
    pool.retain(|key, _| current_generation(runtime(), key));
    let busy = runtime()
        .active
        .lock()
        .map_err(|_| anyhow::anyhow!("LSP activity lock poisoned"))?;
    for activity in busy
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|a| a.root == root)
    {
        active.push(json!({"command": activity.command, "pid":activity.pid, "state":"busy", "idle_seconds":0,
            "indexing":activity.indexing.load(Ordering::Relaxed),"memory_bytes":limits::memory_bytes(activity.pid)}));
    }
    for (key, (last_used, server)) in pool.iter_mut() {
        let key: Value = serde_json::from_str(key)?;
        if key["root"] != json!(root) {
            continue;
        }
        let exited = server.child.try_wait()?.is_some();
        let pid = server.child.id();
        active.push(json!({"command":key["server"],"pid":pid,"state":if exited {"exited"} else {"ready"},"documents":server.documents.len(),"idle_seconds":last_used.elapsed().as_secs(),"indexing":server.state.indexing(),"memory_bytes":pid.and_then(limits::memory_bytes)}));
    }
    Ok(
        json!({"configured":configured,"servers":active,"idle_timeout_seconds":runtime().limits.idle.as_secs(),"max_servers":runtime().limits.max,"low_memory":runtime().limits.low_memory()}),
    )
}

fn is_rust_analyzer(input: &Value) -> bool {
    let command = input["server"].as_str().unwrap_or_default();
    let name = std::path::Path::new(command)
        .file_name()
        .and_then(|s| s.to_str());
    input["language_id"] == "rust" && matches!(name, Some("rust-analyzer" | "rust-analyzer.exe"))
}

fn apply_configuration(runtime: &Runtime, input: &mut Value, cwd: &str) -> Result<()> {
    let extension = std::path::Path::new(input["path"].as_str().unwrap_or(""))
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let extension = format!(".{extension}");
    let root = std::path::Path::new(cwd)
        .canonicalize()?
        .to_string_lossy()
        .into_owned();
    let configs = runtime
        .configurations
        .lock()
        .map_err(|_| anyhow::anyhow!("LSP configuration lock poisoned"))?;
    input["_lsp_generation"] = json!(configs.get(&root).map_or(0, |config| config.generation));
    if input.get("server").is_some() {
        return Ok(());
    }
    if let Some(server) = configs.get(&root).and_then(|config| {
        config
            .servers
            .iter()
            .find(|server| server["extensionToLanguage"][&extension].is_string())
    }) {
        for (source, target) in [
            ("command", "server"),
            ("args", "args"),
            ("env", "env"),
            ("initializationOptions", "initialization_options"),
            ("settings", "settings"),
            ("workspaceFolder", "workspace_folder"),
            ("startupTimeout", "startupTimeout"),
            ("maxRestarts", "maxRestarts"),
        ] {
            if input.get(target).is_none() {
                if let Some(value) = server.get(source) {
                    input[target] = value.clone();
                }
            }
        }
        if input.get("language_id").is_none() {
            input["language_id"] = server["extensionToLanguage"][extension].clone();
        }
        // A plugin can select rust-analyzer before default discovery runs.
        // Respect explicit options and do not send them to other Rust servers.
        if is_rust_analyzer(input) && input.get("initialization_options").is_none() {
            if let Some(options) = servers::by_id("rust").and_then(servers::initialization_options)
            {
                input["initialization_options"] = options;
            }
        }
    }
    Ok(())
}

impl Server {
    async fn shutdown(&mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            for uri in self.documents.keys() {
                send(&mut self.writer, &json!({"jsonrpc":"2.0","method":"textDocument/didClose","params":{"textDocument":{"uri":uri}}})).await?;
            }
            send(&mut self.writer, &json!({"jsonrpc":"2.0","id":999999,"method":"shutdown","params":null})).await?;
            response(&mut self.reader,&mut self.writer,999999,&mut self.state).await?;
            send(&mut self.writer, &json!({"jsonrpc":"2.0","method":"exit"})).await?;
            self.child.wait().await?;
            Ok::<_,anyhow::Error>(())
        }).await;
        let _ = self.child.kill().await;
        let _ = tokio::time::timeout(Duration::from_secs(1), self.child.wait()).await;
    }
}

/// Graceful application shutdown. In-flight requests are bounded and own their
/// subprocesses; dropping a cancelled request kills its server as well.
pub async fn shutdown_all() {
    shutdown_in(runtime()).await;
}
async fn shutdown_in(runtime: &Arc<Runtime>) {
    let servers = std::mem::take(&mut *runtime.pool.lock().await);
    futures::future::join_all(
        servers
            .into_values()
            .map(|(_, mut server)| async move { server.shutdown().await }),
    )
    .await;
}

/// Best-effort feedback only from a previously approved, running server which
/// already owns this document. Never starts a process or opens unrelated files.
pub async fn passive_feedback(cwd: &str, file: &str) -> Option<Value> {
    let _slot = runtime().limits.slots.try_acquire().ok()?;
    // Most file operations have no LSP session. Avoid even reading the file then.
    if pool().try_lock().ok()?.is_empty() {
        return None;
    }
    let root = std::path::Path::new(cwd).canonicalize().ok()?;
    let path = std::path::PathBuf::from(resolve_path(file, cwd).ok()?)
        .canonicalize()
        .ok()?;
    let uri = reqwest::Url::from_file_path(&path).ok()?.to_string();
    let (key, mut server) = {
        let mut pool = pool().try_lock().ok()?;
        let key = pool.iter().find_map(|(key, (used, server))| {
            let identity: Value = serde_json::from_str(key).ok()?;
            (current_generation(runtime(), key)
                && identity["root"] == json!(root)
                && used.elapsed() < runtime().limits.idle
                && server.documents.contains_key(&uri))
            .then(|| key.clone())
        })?;
        let (_, server) = pool.remove(&key)?;
        (key, server)
    };
    if server.child.try_wait().ok()?.is_some() {
        record_passive_failure(&key);
        return None;
    }
    let outcome = tokio::time::timeout(Duration::from_millis(150), async {
        if tokio::fs::metadata(&path).await?.len() > 8 * 1024 * 1024 { bail!("Document too large"); }
        let text = tokio::fs::read_to_string(&path).await?;
        if text.len() > 8 * 1024 * 1024 { bail!("Document too large"); }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hash);
        let hash = hash.finish();
        let (previous, version) = server.documents[&uri];
        if hash != previous {
            server.state.diagnostics.remove(&uri);
            server.state.document_versions.insert(uri.clone(), version + 1);
            // Sending is separately bounded; on a partial write discard the
            // server instead of reusing a corrupted JSON-RPC stream.
            tokio::time::timeout(Duration::from_millis(40), send(&mut server.writer, &json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{"textDocument":{"uri":uri,"version":version+1},"contentChanges":[{"text":text}]}}))).await.context("Passive synchronization timed out")??;
            server.documents.insert(uri.clone(), (hash, version + 1));
        }
        let Server {reader, writer, state, ..} = &mut server;
        // Only the receive future times out normally. Its pending frame buffer
        // is retained. No diagnostics is not an error or a request to restart.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(if hash != previous {75} else {2});
        for _ in 0..64 {
            let message = match tokio::time::timeout_at(deadline, receive_buffered(reader, &mut state.pending_frame)).await {
                Ok(message) => message?,
                Err(_) => break,
            };
            state.handle(writer, &message).await?;
            if state.diagnostics.contains_key(&uri) { break; }
        }
        let Some(current) = state.diagnostics.get(&uri).cloned() else { return Ok(None); };
        let previous = state.reported_diagnostics.get(&uri).cloned().unwrap_or(json!([]));
        state.reported_diagnostics.insert(uri.clone(), current.clone());
        let old = previous.as_array().cloned().unwrap_or_default();
        let new = current.as_array().cloned().unwrap_or_default();
        let additions: Vec<Value> = new.iter().filter(|item| !old.contains(item)).take(20).map(|item| {
            let message: String = item["message"].as_str().unwrap_or("").chars().take(1000).collect();
            json!({"message":message,"severity":item["severity"].as_u64(),"range":{"start":{"line":item["range"]["start"]["line"].as_u64(),"character":item["range"]["start"]["character"].as_u64()},"end":{"line":item["range"]["end"]["line"].as_u64(),"character":item["range"]["end"]["character"].as_u64()}}})
        }).collect();
        if additions.is_empty() && !(new.is_empty() && !old.is_empty()) { return Ok(None); }
        Ok::<_, anyhow::Error>(Some(json!({"path":path,"source":"LSP","diagnostics":additions,"cleared":new.is_empty(),"total":new.len(),"position_encoding":"utf-16","position_base":0})))
    }).await;
    match outcome {
        Ok(Ok(value)) => {
            recycle(runtime().clone(), key, server).await;
            value
        }
        // A cancelled caller drops the server and its process tree immediately.
        // Errors must not invalidate the already successful Read/Edit/Write.
        Ok(Err(error)) => {
            if error.is::<Disconnected>() || error.is::<std::io::Error>() {
                record_passive_failure(&key);
            }
            None
        }
        _ => None,
    }
}

fn record_passive_failure(key: &str) {
    let recovery = runtime()
        .recovery
        .lock()
        .ok()
        .and_then(|entries| entries.get(key).cloned());
    if let Some(recovery) = recovery {
        if let Ok(mut failures) = recovery.try_lock() {
            *failures = failures.saturating_add(1);
        }
    }
}

async fn recycle(runtime: Arc<Runtime>, key: String, server: Server) {
    let inserted = Instant::now();
    let evicted = {
        let mut pool = runtime.pool.lock().await;
        if !current_generation(&runtime, &key) {
            return;
        }
        if runtime.limits.low_memory() {
            pool.clear();
            return;
        }
        let old = if pool.len() >= runtime.limits.max {
            let oldest = pool
                .iter()
                .min_by_key(|(_, (time, _))| *time)
                .map(|(key, _)| key.clone());
            oldest
                .and_then(|key| pool.remove(&key))
                .map(|(_, server)| server)
        } else {
            None
        };
        // Concurrent requests may temporarily use separate servers. Replace and
        // close the previous idle instance instead of leaking its process.
        let replaced = pool
            .insert(key.clone(), (inserted, server))
            .map(|(_, server)| server);
        (old, replaced)
    };
    for mut server in [evicted.0, evicted.1].into_iter().flatten() {
        server.shutdown().await;
    }
    tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + runtime.limits.idle;
        loop {
            tokio::time::sleep_until(
                deadline.min(tokio::time::Instant::now() + Duration::from_secs(5)),
            )
            .await;
            if tokio::time::Instant::now() >= deadline || runtime.limits.low_memory() {
                break;
            }
            if !runtime
                .pool
                .lock()
                .await
                .get(&key)
                .is_some_and(|(time, _)| *time == inserted)
            {
                return;
            }
        }
        let expired = {
            let mut pool = runtime.pool.lock().await;
            if pool.get(&key).is_some_and(|(time, _)| *time == inserted) {
                pool.remove(&key)
            } else {
                None
            }
        };
        if let Some((_, mut server)) = expired {
            server.shutdown().await;
        }
    });
}

#[derive(Default)]
struct ClientState {
    progress: std::collections::HashSet<String>,
    observed_indexing: Arc<AtomicBool>,
    busy: bool,
    pending_frame: Vec<u8>,
    reported_diagnostics: HashMap<String, Value>,
    diagnostics: std::collections::HashMap<String, Value>,
    document_versions: HashMap<String, i64>,
    settings: Value,
    workspace_folders: Value,
}

impl ClientState {
    fn indexing(&self) -> bool {
        self.busy || !self.progress.is_empty()
    }

    async fn handle(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
        message: &Value,
    ) -> Result<()> {
        let method = message["method"].as_str().unwrap_or("");
        let params = &message["params"];
        if method == "$/progress" && !params["token"].is_null() {
            let token = params["token"].to_string();
            match params["value"]["kind"].as_str() {
                Some("begin" | "report") if self.progress.len() < 128 && token.len() <= 512 => {
                    self.progress.insert(token);
                }
                Some("end") => {
                    self.progress.remove(&token);
                }
                _ => {}
            }
        } else if method == "experimental/serverStatus" {
            if let Some(quiescent) = params["quiescent"].as_bool() {
                self.busy = !quiescent;
            }
        }
        self.observed_indexing
            .store(self.indexing(), Ordering::Relaxed);
        if method == "textDocument/publishDiagnostics" {
            if let Some(uri) = message["params"]["uri"].as_str() {
                if let Some(current_version) = self.document_versions.get(uri) {
                    if message["params"]["version"]
                        .as_i64()
                        .is_none_or(|version| version >= *current_version)
                    {
                        self.diagnostics
                            .insert(uri.into(), message["params"]["diagnostics"].clone());
                    }
                }
            }
        }
        if let Some(id) = message.get("id") {
            let result = match method {
                "workspace/configuration" => Some(Value::Array(
                    message["params"]["items"]
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .map(|item| {
                                    let mut value = &self.settings;
                                    if let Some(section) = item["section"].as_str() {
                                        for key in section.split('.') {
                                            value = &value[key];
                                        }
                                    }
                                    value.clone()
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                )),
                "workspace/workspaceFolders" => Some(self.workspace_folders.clone()),
                "client/registerCapability"
                | "client/unregisterCapability"
                | "window/workDoneProgress/create" => Some(Value::Null),
                "workspace/applyEdit" => {
                    Some(json!({"applied":false,"failureReason":"LSP queries are read-only"}))
                }
                _ => None,
            };
            let reply = match result {
                Some(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                None => {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Client operation is not supported"}})
                }
            };
            send(writer, &reply).await?;
        }
        Ok(())
    }
}

async fn send(writer: &mut (impl AsyncWrite + Unpin), value: &Value) -> Result<()> {
    let body = serde_json::to_vec(value)?;
    writer
        .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
        .await?;
    writer.write_all(&body).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
async fn receive(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    receive_buffered(reader, &mut Vec::new()).await
}

// Partial headers and bodies live outside the future, so a passive deadline can
// cancel a read without losing framing for the next explicit LSP request.
async fn receive_buffered(
    reader: &mut (impl AsyncBufRead + Unpin),
    pending: &mut Vec<u8>,
) -> Result<Value> {
    loop {
        if let Some(end) = pending.windows(4).position(|part| part == b"\r\n\r\n") {
            if end > 8192 {
                bail!("LSP headers exceed 8 KiB");
            }
            let header = std::str::from_utf8(&pending[..end])?;
            let length = header
                .lines()
                .find_map(|line| {
                    line.split_once(':')
                        .filter(|(name, _)| name.eq_ignore_ascii_case("Content-Length"))
                        .map(|(_, value)| value.trim().parse::<usize>())
                })
                .context("LSP Content-Length is missing")??;
            if length > 8 * 1024 * 1024 {
                bail!("LSP message exceeds 8 MiB");
            }
            if pending.len() >= end + 4 + length {
                let value = serde_json::from_slice(&pending[end + 4..end + 4 + length])?;
                pending.drain(..end + 4 + length);
                return Ok(value);
            }
        } else if pending.len() > 8192 {
            bail!("LSP headers exceed 8 KiB");
        }
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Err(Disconnected.into());
        }
        let count = available.len().min(8192);
        pending.extend_from_slice(&available[..count]);
        reader.consume(count);
    }
}

#[derive(Debug)]
struct ProtocolError {
    code: i64,
    message: String,
}
impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Language server error {}: {}", self.code, self.message)
    }
}
impl std::error::Error for ProtocolError {}

async fn response(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    id: u64,
    state: &mut ClientState,
) -> Result<Value> {
    loop {
        let message = receive_buffered(reader, &mut state.pending_frame).await?;
        if message.get("method").is_some() {
            state.handle(writer, &message).await?;
            continue;
        }
        if message["id"] == id {
            if let Some(error) = message.get("error") {
                return Err(ProtocolError {
                    code: error["code"].as_i64().unwrap_or(0),
                    message: error["message"]
                        .as_str()
                        .unwrap_or("Request failed")
                        .chars()
                        .take(512)
                        .collect(),
                }
                .into());
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }
}
