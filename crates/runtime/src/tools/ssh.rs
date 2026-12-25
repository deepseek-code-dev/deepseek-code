//! On-demand `SSH` tool: runs one command on a remote host through the local
//! OpenSSH client, using a saved connection profile. Profiles are kept in the
//! same file as the database connections, in a table of their own, so an SSH
//! and a database connection can share a name.

use anyhow::{anyhow, bail, ensure, Context, Result};
use deepseek_code_vault::{valid_name, References};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use super::connections::{default_path as default_store_path, open};
use super::database::find_on_path;
use super::database::{optional_non_empty, require_non_empty};
use super::ToolDefinition;

pub(crate) mod dev;
mod shared;

pub(crate) const SSH_NAME: &str = "SSH";

const VAULT_PREFIX: &str = "vault://";

const FOREGROUND_MS: u64 = 60_000;
const DEFAULT_TIMEOUT_MS: u64 = MAX_TIMEOUT_MS;
const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Set only on the `ssh` process, which starts this executable to ask for it.
const ASKPASS_ENV: &str = "DEEPSEEK_CODE_SSH_PASSWORD";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Profile {
    name: String,
    host: String,
    port: Option<u16>,
    username: Option<String>,
    password: Option<String>,
    identity_file: Option<String>,
    updated_at: String,
}

impl Profile {
    fn describe(&self) -> Value {
        json!({
            "name": self.name,
            "host": self.host,
            "port": self.port,
            "username": self.username,
            "auth": match self.password.as_deref() {
                Some(password) if password.starts_with(VAULT_PREFIX) => password,
                Some(_) => "password",
                None => "key",
            },
            "identity_file": self.identity_file,
        })
    }

    /// Fills in a login saved as Vault references. The values stay in this call.
    fn resolve(&mut self) -> Result<Option<References>> {
        let refs =
            |value: &Option<String>| value.as_ref().is_some_and(|v| v.starts_with(VAULT_PREFIX));
        if !refs(&self.username) && !refs(&self.password) {
            return Ok(None);
        }
        let vault = super::vault::current().with_context(|| {
            format!(
                "The login of `{}` is in the Vault, which this call cannot read. Ask the user to unlock it with /vault and then send the message again. A subagent or a shell command has no Vault access: call the SSH tool directly in the main conversation.",
                self.name
            )
        })?;
        for value in [&mut self.username, &mut self.password] {
            if let Some(text) = value.as_mut().filter(|v| v.starts_with(VAULT_PREFIX)) {
                *text = vault
                    .expand(text)
                    .with_context(|| format!("Reading {text} for `{}`", self.name))?;
            }
        }
        Ok(Some(vault))
    }
}

pub(crate) fn definition() -> ToolDefinition {
    ToolDefinition {
        summary: Some(
            "Run commands on remote hosts over SSH using saved connection profiles (save/list/delete/run), with password or key login"
                .into(),
        ),
        name: SSH_NAME.into(),
        description: "Run a command on a remote host over SSH using a saved connection profile. \
Use `action: \"save\"` once to store `{name, host, port?, username?, password? | identity_file?}`, \
then run commands with `{\"name\":\"<profile>\",\"command\":\"...\"}` (defaults to `action: \"run\"`). \
Leave out `password` for key login: the SSH agent, the default keys and `~/.ssh/config` are used, and `host` may be an alias from that file. \
To copy a file, pass its local path as `stdin_file` and read standard input remotely, e.g. `{\"name\":\"web\",\"command\":\"cat > /srv/index.html.new && mv /srv/index.html.new /srv/index.html\",\"stdin_file\":\"dist/index.html\"}`; do not run `ssh` or `scp` in Bash for that. \
Commands run as written in the remote login shell; use `grep` unless you know `rg` is available there. \
Each call is a new non-interactive session: the remote directory and variables are not kept. \
In a managed session the same command moves to the background after 60 seconds, or immediately with run_in_background. Continue independent work or end the turn; completion notifies you. Do not poll, wait or rerun it. Timeout and TaskStop close the local client; the remote command may still run. \
Calls in quick succession share one login, so put independent steps in one `command` or in parallel calls, and do not write your own connection wrapper. \
When the login is in the Vault, save the references instead of the values: `{\"action\":\"save\",\"name\":\"router\",\"host\":\"192.0.2.1\",\"username\":\"vault://router/username\",\"password\":\"vault://router/password\"}`; they are read at each call. \
Also supports `action: \"list\"` (pass `host` to look up one host without listing the others) and `action: \"delete\"`; passwords are never echoed back."
            .into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["run", "save", "list", "delete"],
                    "default": "run",
                    "description": "Operation to perform: run a command (default), save a connection profile, list saved profiles, or delete a profile."
                },
                "name": {
                    "type": "string",
                    "description": "Saved connection profile name (required for run, save, delete)."
                },
                "command": {
                    "type": "string",
                    "description": "Command for the remote shell (required for action=\"run\")."
                },
                "stdin_file": {
                    "type": "string",
                    "description": "Local file sent unchanged to the command's standard input (for action=\"run\"). Without it the input is empty."
                },
                "host": {
                    "type": "string",
                    "description": "Host name, address, or (with key login) alias from ~/.ssh/config (required for action=\"save\"). With action=\"list\", return only the profiles saved under this host or name."
                },
                "port": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 65535,
                    "description": "SSH port (for action=\"save\"; default 22 or the value in ~/.ssh/config)."
                },
                "username": {
                    "type": "string",
                    "description": "Remote user (for action=\"save\"; required with a password). Can be a `vault://name/field` reference."
                },
                "password": {
                    "type": "string",
                    "description": "Login password (for action=\"save\"; stored locally and never echoed). Prefer a `vault://name/field` reference; only the reference is stored. Leave out for key login."
                },
                "identity_file": {
                    "type": "string",
                    "description": "Private key file for key login (for action=\"save\"; only needed when it is not a default key)."
                },
                "new_connection": {
                    "type": "boolean",
                    "description": "Log in again instead of sharing the open connection (for action=\"run\"). Use it to test a changed SSH server, key or password."
                },
                "run_in_background": {
                    "type": "boolean",
                    "description": "For run: return a managed task ID immediately. The total timeout still applies."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1000,
                    "maximum": MAX_TIMEOUT_MS,
                    "default": DEFAULT_TIMEOUT_MS,
                    "description": "Total time including login and background execution in milliseconds (default and maximum 600000)."
                }
            },
            "additionalProperties": false
        }),
    }
}

/// Answers the `ssh` process that asks for the password of its connection.
/// Returns the exit code when this process was started for that purpose.
pub(super) fn run_askpass_from_env() -> Option<i32> {
    let password = std::env::var(ASKPASS_ENV).ok()?;
    println!("{password}");
    Some(0)
}

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS ssh_connections (
    name TEXT PRIMARY KEY,
    host TEXT NOT NULL,
    port INTEGER,
    username TEXT,
    password TEXT,
    identity_file TEXT,
    updated_at TEXT NOT NULL
);";

const COLUMNS: &str = "name, host, port, username, password, identity_file, updated_at";

fn read_profile(row: &rusqlite::Row<'_>) -> rusqlite::Result<Profile> {
    Ok(Profile {
        name: row.get(0)?,
        host: row.get(1)?,
        port: row.get(2)?,
        username: row.get(3)?,
        password: row.get(4)?,
        identity_file: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

pub(super) fn insert(conn: &Connection, profile: &Profile) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO ssh_connections
             (name, host, port, username, password, identity_file, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            profile.name,
            profile.host,
            profile.port,
            profile.username,
            profile.password,
            profile.identity_file,
            chrono::Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
}

fn get(store_path: &Path, name: &str) -> Result<Profile> {
    open(store_path)?
        .query_row(
            &format!("SELECT {COLUMNS} FROM ssh_connections WHERE name = ?1"),
            [name],
            read_profile,
        )
        .optional()?
        .ok_or_else(|| {
            anyhow!("SSH connection `{name}` not found. Save it first with action: \"save\".")
        })
}

fn list(store_path: &Path) -> Result<Vec<Value>> {
    let conn = open(store_path)?;
    let mut stmt = conn.prepare(&format!(
        "SELECT {COLUMNS} FROM ssh_connections ORDER BY name"
    ))?;
    let rows = stmt.query_map([], read_profile)?;
    rows.map(|row| Ok(row?.describe())).collect()
}

pub(super) fn profile_from_input(input: &Value, cwd: &str) -> Result<Profile> {
    let mut host = require_non_empty(input, "host")?;
    let mut username = optional_non_empty(input, "username");
    if let (None, Some((user, rest))) = (username, host.rsplit_once('@')) {
        username = Some(user);
        host = rest;
    }
    // A leading dash would be read as an option of the local client.
    ensure!(
        !host.is_empty() && !host.starts_with('-') && !host.contains(char::is_whitespace),
        "Invalid SSH host"
    );
    let password = input["password"]
        .as_str()
        .filter(|password| !password.is_empty());
    let identity_file = optional_non_empty(input, "identity_file");
    for value in [username, password].into_iter().flatten() {
        ensure!(
            !value.contains(VAULT_PREFIX) || is_reference(value),
            "Expected one Vault reference, vault://name/field"
        );
    }
    ensure!(
        password.is_none() || identity_file.is_none(),
        "Use either `password` or `identity_file`, not both"
    );
    ensure!(
        password.is_none() || username.is_some(),
        "`username` is required with a password"
    );
    Ok(Profile {
        name: require_non_empty(input, "name")?.to_owned(),
        host: host.to_owned(),
        port: match input["port"].as_u64() {
            Some(port) => Some(
                u16::try_from(port)
                    .ok()
                    .filter(|port| *port > 0)
                    .context("Invalid port")?,
            ),
            None => None,
        },
        username: username.map(str::to_owned),
        password: password.map(str::to_owned),
        identity_file: identity_file.map(|path| {
            if path.starts_with('~') {
                path.to_owned()
            } else {
                Path::new(cwd).join(path).to_string_lossy().into_owned()
            }
        }),
        updated_at: String::new(),
    })
}

fn is_reference(value: &str) -> bool {
    value
        .strip_prefix(VAULT_PREFIX)
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(name, field)| valid_name(name) && valid_name(field))
}

fn ssh_command(
    ssh: &Path,
    profile: &Profile,
    control: &[String],
    command: &str,
) -> Result<Command> {
    let mut cmd = client(ssh, profile)?;
    cmd.args(control);
    // The client also reads options after the host, so `--` has to follow it.
    cmd.arg(&profile.host).arg("--").arg(command);
    Ok(cmd)
}

/// The client with its login options, up to but not including the host.
fn client(ssh: &Path, profile: &Profile) -> Result<Command> {
    crate::subprocess::check()?;
    let mut cmd = Command::new(ssh);
    cmd.args(["-T", "-o", "ConnectTimeout=10"]);
    cmd.args(["-o", "ServerAliveInterval=15"]);
    // Output and files are mostly text; this cuts their transfer time.
    cmd.args(["-o", "Compression=yes"]);
    // Records a new host's key; a changed key is still refused.
    cmd.args(["-o", "StrictHostKeyChecking=accept-new"]);
    if let Some(password) = &profile.password {
        // Without the configuration files no jump host can be asked for, and
        // so receive, a password that belongs to the target.
        cmd.args(["-F", "none", "-o", "PubkeyAuthentication=no"]);
        cmd.args([
            "-o",
            "PreferredAuthentications=password,keyboard-interactive",
        ]);
        cmd.args(["-o", "NumberOfPasswordPrompts=1"]);
        cmd.env("SSH_ASKPASS", crate::executable::askpass()?)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(ASKPASS_ENV, password);
        // Clients before 8.4 ignore SSH_ASKPASS_REQUIRE but need a display.
        if std::env::var_os("DISPLAY").is_none() {
            cmd.env("DISPLAY", ":0");
        }
    } else {
        cmd.args(["-o", "BatchMode=yes"]);
        if let Some(path) = &profile.identity_file {
            cmd.args(["-o", "IdentitiesOnly=yes", "-i", path]);
        }
    }
    if let Some(port) = profile.port {
        cmd.arg("-p").arg(port.to_string());
    }
    if let Some(username) = &profile.username {
        cmd.arg("-l").arg(username);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(super::CREATE_NO_WINDOW);
    Ok(cmd)
}

#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    truncated: bool,
    written: usize,
    log: Option<std::fs::File>,
}

impl Captured {
    fn open(path: Option<&Path>) -> Result<Self> {
        Ok(Self {
            log: path.map(std::fs::File::create).transpose()?,
            ..Self::default()
        })
    }

    // A live preview is an append-only log. Never publish a partial line
    // (a credential or UTF-8 character may span two pipe reads).
    fn publish(&mut self, end: usize, secrets: &[String]) -> std::io::Result<()> {
        if let Some(file) = &mut self.log {
            let raw = String::from_utf8_lossy(&self.bytes[self.written..end]);
            let safe = crate::services::compaction::credentials::masked(&raw, secrets);
            file.write_all(safe.as_bytes())?;
            self.written = end;
        }
        Ok(())
    }

    /// Reads to the end so the remote command is never blocked, and keeps the start.
    async fn fill(
        &mut self,
        reader: Option<impl AsyncRead + Unpin>,
        vault: Option<&References>,
        secrets: &[String],
    ) -> std::io::Result<()> {
        let Some(mut reader) = reader else {
            return Ok(());
        };
        let mut chunk = [0u8; 8192];
        let (mut pending, mut masked) = (Vec::new(), Vec::new());
        loop {
            let read = reader.read(&mut chunk).await?;
            let data = if let Some(vault) = vault {
                vault.mask_chunk(&mut pending, &chunk[..read], &mut masked);
                &masked[..]
            } else {
                &chunk[..read]
            };
            let room = MAX_OUTPUT_BYTES - self.bytes.len();
            let kept = &data[..data.len().min(room)];
            self.bytes.extend_from_slice(kept);
            self.truncated |= data.len() > room;
            if let Some(at) = kept.iter().rposition(|&b| b == b'\n') {
                self.publish(self.bytes.len() - kept.len() + at + 1, secrets)?;
            }
            if read == 0 {
                return Ok(());
            }
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).trim_end().to_owned()
    }
}

async fn run(cmd: Command, timeout_ms: u64) -> Result<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    run_until(
        cmd,
        deadline,
        timeout_ms,
        &mut Captured::default(),
        &mut Captured::default(),
        None,
        &[],
    )
    .await
}

fn timeout_error(timeout_ms: u64) -> String {
    format!("No result after {timeout_ms}ms; the connection was closed, but the remote command may still be running")
}

async fn run_until(
    mut cmd: Command,
    deadline: tokio::time::Instant,
    timeout_ms: u64,
    out: &mut Captured,
    err: &mut Captured,
    vault: Option<&References>,
    secrets: &[String],
) -> Result<Value> {
    ensure!(
        tokio::time::Instant::now() < deadline,
        "SSH login timed out before the command started"
    );
    let mut child = cmd.spawn().context("Starting the ssh client")?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let finished = tokio::time::timeout_at(deadline, async {
        tokio::try_join!(
            child.wait(),
            out.fill(stdout, vault, secrets),
            err.fill(stderr, vault, secrets)
        )
    })
    .await;
    let mut result = json!({
        "stdout": out.text(),
        "stderr": err.text(),
    });
    if out.truncated {
        result["stdout_truncated"] = json!(true);
    }
    if err.truncated {
        result["stderr_truncated"] = json!(true);
    }
    match finished {
        Ok(done) => {
            let status = done.context("Running the ssh client")?.0;
            result["success"] = json!(status.success());
            result["exit_code"] = json!(status.code());
        }
        Err(_) => {
            let _ = child.kill().await;
            result["success"] = json!(false);
            result["timed_out"] = json!(true);
            result["error"] = json!(timeout_error(timeout_ms));
        }
    }
    Ok(result)
}

struct RemoteCommand {
    ssh: PathBuf,
    profile: Profile,
    command: String,
    fresh: bool,
    timeout_ms: u64,
    vault: Option<References>,
    stdin: Option<std::fs::File>,
}

/// Opens a local file to send to the host. Only a file that the Read tool may
/// show without asking can leave this computer this way.
fn open_stdin(raw: &str, cwd: &str) -> Result<std::fs::File> {
    use crate::permissions::{PermissionContext, PermissionResult};
    let path = PathBuf::from(super::resolve_read_path(raw, cwd)?)
        .canonicalize()
        .with_context(|| format!("stdin_file {raw}"))?;
    ensure!(path.is_file(), "stdin_file {raw} is not a regular file");
    if let Some(manager) = super::path_scope::permission_manager() {
        let name = path.to_string_lossy().into_owned();
        let decision = manager.evaluate_permission(&PermissionContext {
            mcp_read_only: false,
            tool_name: "Read".into(),
            tool_input: json!({"file_path": name}),
            conversation_id: super::background_shell::managed_session_context()
                .map(|(_, session, _)| session)
                .unwrap_or_default(),
            user_id: None,
            workspace_path: Some(cwd.into()),
        });
        ensure!(
            decision.result == PermissionResult::Granted
                && (super::path_scope::bypass_permissions()
                    || !crate::permissions::file_requires_explicit_approval(&name, Path::new(cwd))),
            "stdin_file {raw} may not be read without approval, so it was not sent"
        );
    }
    std::fs::File::open(&path).with_context(|| format!("stdin_file {raw}"))
}

impl RemoteCommand {
    async fn execute(self, background: bool) -> Result<Value> {
        use super::background_shell::{managed_session_context, run_foreground_managed};
        let Some((root, session, id)) = managed_session_context() else {
            ensure!(
                !background,
                "Background SSH requires an owning engine session"
            );
            return self.run(None).await;
        };
        // Never put a remote command, resolved username or login in task metadata.
        let label = format!("SSH({})", self.profile.name);
        let total = self.timeout_ms;
        let wait = (!background).then_some(if total > FOREGROUND_MS {
            Duration::from_millis(FOREGROUND_MS)
        } else {
            Duration::MAX // the shorter SSH deadline ends the call, not a promotion
        });
        match run_foreground_managed(
            root,
            session,
            id,
            wait,
            &label,
            &label,
            move |logs| tokio::spawn(self.run(Some(logs))),
            std::convert::identity,
        )
        .await?
        {
            Ok(value) => Ok(value),
            Err(mut receipt) => {
                receipt["total_timeout_ms"] = json!(total);
                receipt["message"] = json!(format!("{} SSH has a {total} ms total deadline including login. Stopping the local client may leave the remote command running.", receipt["message"].as_str().unwrap_or_default()));
                Ok(receipt)
            }
        }
    }

    async fn run(mut self, logs: Option<(PathBuf, PathBuf)>) -> Result<Value> {
        let timeout = self.timeout_ms;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout);
        let mut out = Captured::open(logs.as_ref().map(|p| p.0.as_path()))?;
        let mut err = Captured::open(logs.as_ref().map(|p| p.1.as_path()))?;
        let secrets = self.profile.password.as_slice();
        let redact = |text: &str| {
            let clean = self
                .vault
                .as_ref()
                .map_or_else(|| text.to_owned(), |v| v.redact(text));
            crate::services::compaction::credentials::masked(&clean, secrets)
        };
        let login = shared::connect(&self.ssh, &self.profile, self.fresh, timeout);
        let mut command_started = false;
        let mut result = match tokio::time::timeout_at(deadline, login).await {
            Err(_) => {
                json!({"success":false,"timed_out":true,"error":"SSH login timed out before the command started"})
            }
            Ok(Err(error)) => return Err(error),
            Ok(Ok(shared::Login::Failed(value))) => value,
            Ok(Ok(shared::Login::Ready { control, notice })) => {
                let mut cmd = ssh_command(&self.ssh, &self.profile, &control, &self.command)?;
                if let Some(file) = self.stdin.take() {
                    cmd.stdin(Stdio::from(file));
                }
                command_started = true;
                if !notice.is_empty() {
                    if let Some(file) = &mut err.log {
                        writeln!(file, "{}", redact(&notice))?;
                    }
                }
                let mut result = run_until(
                    cmd,
                    deadline,
                    timeout,
                    &mut out,
                    &mut err,
                    self.vault.as_ref(),
                    secrets,
                )
                .await?;
                if !notice.is_empty() {
                    result["stderr"] = json!(format!("{notice}\n{}", err.text()).trim_end());
                }
                result
            }
        };
        for (key, stream) in [("stdout", &mut out), ("stderr", &mut err)] {
            if let Some(text) = result[key].as_str() {
                result[key] = json!(redact(text));
            }
            stream.publish(stream.bytes.len(), secrets)?;
            if let Some(file) = &mut stream.log {
                if stream.truncated {
                    writeln!(file, "\n[output truncated]")?;
                }
                if !command_started {
                    if let Some(text) = result[key].as_str().filter(|s| !s.is_empty()) {
                        writeln!(file, "{text}")?;
                    }
                }
                if key == "stderr" {
                    if let Some(error) = result["error"].as_str() {
                        writeln!(file, "\n{error}")?;
                    }
                }
            }
        }
        Ok(result)
    }
}

// Keep the login, pipes and task-owner futures out of the engine's Send proof.
pub(crate) fn execute(input: Value, cwd: &str) -> futures::future::BoxFuture<'_, Result<Value>> {
    Box::pin(async move { execute_with_store(&default_store_path()?, input, cwd).await })
}

pub(crate) fn execute_blocking(input: Value, cwd: &str) -> Result<Value> {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(execute(input, cwd))),
        Err(_) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(execute(input, cwd)),
    }
}

async fn execute_with_store(store_path: &Path, input: Value, cwd: &str) -> Result<Value> {
    match optional_non_empty(&input, "action").unwrap_or("run") {
        "save" => {
            let profile = profile_from_input(&input, cwd)?;
            insert(&open(store_path)?, &profile)?;
            let mut saved = profile.describe();
            saved["status"] = json!("saved");
            Ok(saved)
        }
        "list" => {
            let mut connections = list(store_path)?;
            let Some(host) = optional_non_empty(&input, "host") else {
                return Ok(json!({ "connections": connections }));
            };
            let wanted = host.rsplit('@').next().unwrap_or(host);
            connections.retain(|profile| {
                ["name", "host"].into_iter().any(|key| {
                    profile[key]
                        .as_str()
                        .is_some_and(|v| v.eq_ignore_ascii_case(wanted))
                })
            });
            if connections.is_empty() {
                let message = format!("No saved connection for `{host}`.");
                return Ok(json!({ "connections": [], "message": message }));
            }
            Ok(json!({ "connections": connections }))
        }
        "delete" => {
            let name = require_non_empty(&input, "name")?;
            let deleted =
                open(store_path)?.execute("DELETE FROM ssh_connections WHERE name = ?1", [name])?;
            Ok(json!({ "name": name, "deleted": deleted > 0 }))
        }
        "run" => {
            let mut profile = get(store_path, require_non_empty(&input, "name")?)?;
            let command = require_non_empty(&input, "command")?;
            let stdin = optional_non_empty(&input, "stdin_file")
                .map(|path| open_stdin(path, cwd))
                .transpose()?;
            let ssh = find_on_path("ssh").context("ssh client not found on PATH")?;
            let timeout_ms = input["timeout_ms"]
                .as_u64()
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .clamp(1_000, MAX_TIMEOUT_MS);
            let vault = profile.resolve()?;
            let fresh = input["new_connection"].as_bool().unwrap_or(false);
            RemoteCommand {
                ssh,
                profile,
                command: command.to_owned(),
                fresh,
                timeout_ms,
                vault,
                stdin,
            }
            .execute(input["run_in_background"] == true)
            .await
        }
        other => bail!("Unknown SSH action `{other}` (expected run, save, list, delete)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(cmd: &Command) -> Vec<String> {
        cmd.as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn env(cmd: &Command, name: &str) -> Option<String> {
        let (_, value) = cmd.as_std().get_envs().find(|(key, _)| *key == name)?;
        value.map(|value| value.to_string_lossy().into_owned())
    }

    #[test]
    fn remote_search_does_not_assume_ripgrep_is_installed() {
        let tool = definition();
        assert!(tool.description.contains("remote login shell"));
        assert!(tool.description.contains("use `grep` unless you know `rg`"));
    }

    #[tokio::test]
    async fn profiles_are_saved_listed_without_passwords_and_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("connections.sqlite");
        let cwd = dir.path().to_string_lossy().into_owned();
        let call = |input: Value| execute_with_store(&store, input, &cwd);

        let saved = call(json!({"action": "save", "name": "test", "host": "root@10.0.0.1", "password": " s3cret "}))
            .await
            .unwrap();
        assert_eq!(saved["username"], "root");
        assert_eq!(saved["host"], "10.0.0.1");
        assert_eq!(saved["auth"], "password");
        call(
            json!({"action": "save", "name": "keys", "host": "build", "identity_file": "id_test"}),
        )
        .await
        .unwrap();
        for wanted in ["BUILD", "keys", "me@build"] {
            let one = call(json!({"action": "list", "host": wanted}))
                .await
                .unwrap();
            assert_eq!(one["connections"].as_array().unwrap().len(), 1, "{one}");
            assert_eq!(one["connections"][0]["name"], "keys");
        }
        // Looking for an unsaved host must not reveal the saved ones.
        let none = call(json!({"action": "list", "host": "10.0.0.2"}))
            .await
            .unwrap();
        assert_eq!(
            none,
            json!({"connections": [], "message": "No saved connection for `10.0.0.2`."})
        );
        let listed = call(json!({"action": "list"})).await.unwrap();
        assert!(!format!("{saved}{listed}").contains("s3cret"));
        assert_eq!(listed["connections"][0]["name"], "keys");
        assert_eq!(listed["connections"][0]["auth"], "key");
        assert_eq!(get(&store, "test").unwrap().password.unwrap(), " s3cret ");
        let key = get(&store, "keys").unwrap().identity_file.unwrap();
        assert_eq!(Path::new(&key), dir.path().join("id_test"));

        // Saving again without a password switches the profile to key login.
        call(json!({"action": "save", "name": "test", "host": "10.0.0.1"}))
            .await
            .unwrap();
        assert_eq!(get(&store, "test").unwrap().password, None);
        let deleted = call(json!({"action": "delete", "name": "test"})).await;
        assert_eq!(deleted.unwrap()["deleted"], true);
        let missing = call(json!({"name": "test", "command": "id"})).await;
        assert!(missing.unwrap_err().to_string().contains("not found"));
    }

    #[tokio::test]
    async fn vault_logins_store_references_and_need_vault_access() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("connections.sqlite");
        let save = json!({"action": "save", "name": "router", "host": "h",
            "username": "vault://router/username", "password": "vault://router/password"});
        let saved = execute_with_store(&store, save, "/").await.unwrap();
        assert_eq!(saved["auth"], "vault://router/password");
        let run = json!({"name": "router", "command": "id"});
        let denied = execute_with_store(&store, run, "/").await.unwrap_err();
        assert!(
            denied.to_string().contains("unlock it with /vault"),
            "{denied}"
        );

        let vault = deepseek_code_vault::Vault::open(dir.path()).unwrap();
        vault.initialize(Some("fixture password")).unwrap();
        let fields = [("username", "root"), ("password", "s3cret")];
        vault
            .save(
                &deepseek_code_vault::Entry {
                    name: "router".into(),
                    fields: fields.map(|(name, _)| name.into()).into(),
                    ..Default::default()
                },
                &fields
                    .map(|(name, value)| (name.into(), value.to_owned().into()))
                    .into(),
            )
            .unwrap();
        let mut profile = get(&store, "router").unwrap();
        super::super::vault::scope(Some(vault), async {
            let refs = profile.resolve().unwrap().unwrap();
            assert_eq!(refs.redact("root s3cret"), "root [REDACTED]");
        })
        .await;
        assert_eq!(profile.username.as_deref(), Some("root"));
        assert_eq!(profile.password.as_deref(), Some("s3cret"));
        assert!(!format!("{:?}", get(&store, "router").unwrap()).contains("s3cret"));
    }

    #[test]
    fn unusable_profiles_are_refused() {
        for input in [
            json!({"name": "a", "host": "-oProxyCommand=id"}),
            json!({"name": "a", "host": "root@-oProxyCommand=id"}),
            json!({"name": "a", "host": "h", "password": "p"}),
            json!({"name": "a", "host": "h", "username": "u", "password": "p", "identity_file": "k"}),
            json!({"name": "a", "host": "h", "port": 70000}),
            json!({"name": "a", "host": "h", "username": "u", "password": "vault://router"}),
            json!({"name": "a", "host": "h", "username": "x-vault://router/username"}),
            json!({"host": "h"}),
        ] {
            assert!(profile_from_input(&input, "/").is_err(), "{input}");
        }
    }

    #[test]
    fn password_stays_out_of_the_arguments_and_the_command_is_not_parsed() {
        let mut profile = Profile {
            name: "test".into(),
            host: "10.0.0.1".into(),
            port: Some(2222),
            username: Some("root".into()),
            password: Some("s3cret".into()),
            identity_file: None,
            updated_at: String::new(),
        };
        let cmd = ssh_command(Path::new("ssh"), &profile, &[], "-oProxyCommand=id").unwrap();
        let shown = args(&cmd);
        assert!(!shown.iter().any(|arg| arg.contains("s3cret")));
        assert!(shown.windows(2).any(|pair| pair == ["-F", "none"]));
        assert!(shown.ends_with(
            &[
                "-p",
                "2222",
                "-l",
                "root",
                "10.0.0.1",
                "--",
                "-oProxyCommand=id"
            ]
            .map(str::to_owned)
        ));
        assert_eq!(env(&cmd, ASKPASS_ENV).as_deref(), Some("s3cret"));
        assert_eq!(env(&cmd, "SSH_ASKPASS_REQUIRE").as_deref(), Some("force"));

        profile.password = None;
        profile.identity_file = Some("/keys/id".into());
        let cmd = ssh_command(Path::new("ssh"), &profile, &[], "id").unwrap();
        let shown = args(&cmd);
        assert!(shown.contains(&"BatchMode=yes".to_owned()) && !shown.contains(&"-F".to_owned()));
        assert!(shown.windows(2).any(|pair| pair == ["-i", "/keys/id"]));
        assert_eq!(env(&cmd, ASKPASS_ENV), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_ssh_runs_once_and_preserves_deadline_redaction_and_cancellation() {
        use crate::tools::{background_shell as bg, tasks};
        use std::os::unix::fs::PermissionsExt;
        crate::config::OrchestrationConfig::init_global().unwrap();
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        let ssh = root.path().join("ssh");
        std::fs::write(
            &ssh,
            r#"#!/bin/sh
echo started >> "$0.starts"
printf 'first\npassword=redac'
sleep 0.05
printf 'tion-test\n'
echo warning >&2
exec sleep 30
"#,
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let command = |timeout_ms| RemoteCommand {
            ssh: ssh.clone(),
            profile: Profile {
                name: "fixture".into(),
                host: "localhost".into(),
                ..Default::default()
            },
            command: "sensitive-command".into(),
            fresh: true,
            timeout_ms,
            vault: None,
            stdin: None,
        };
        assert!(command(1000).execute(true).await.is_err());
        assert!(!ssh.with_extension("starts").exists());
        let owner = Some((root.path().to_owned(), session.clone()));
        let task = |name, id: &str| {
            tasks::execute_for_session(name, json!({"task_id":id}), root.path(), &session).unwrap()
        };
        for background in [false, true] {
            let timeout = if background {
                DEFAULT_TIMEOUT_MS
            } else {
                1_000
            };
            let run = bg::scope(
                owner.clone(),
                bg::FOREGROUND_CALL
                    .scope("fixture-call".into(), command(timeout).execute(background)),
            );
            let promote = async {
                if !background {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    bg::request_background_call(root.path(), &session, "fixture-call").unwrap();
                }
            };
            let (receipt, ()) = tokio::join!(run, promote);
            let receipt = receipt.unwrap();
            assert_eq!(receipt["status"], "running");
            assert_eq!(receipt["total_timeout_ms"], timeout);
            let id = receipt["task_id"].as_str().unwrap();
            assert_eq!(task("TaskGet", id)["status"], "running");
            let finished = tokio::time::timeout(Duration::from_secs(5), async {
                let mut stopped = false;
                loop {
                    // A terminal TaskGet consumes the notification we want to check.
                    let snapshot = bg::inspect(root.path(), &session, id).unwrap();
                    assert!(!snapshot.to_string().contains("redaction-test"));
                    assert!(!snapshot.to_string().contains("sensitive-command"));
                    if snapshot["status"] != "running" {
                        break snapshot;
                    }
                    if background
                        && !stopped
                        && snapshot["stderr"]
                            .as_str()
                            .unwrap_or_default()
                            .contains("warning")
                    {
                        task("TaskStop", id);
                        stopped = true;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
            })
            .await
            .unwrap();
            assert!(finished["stdout"]
                .as_str()
                .unwrap()
                .contains("first\npassword=[REDACTED]"));
            if background {
                assert_eq!(finished["status"], "cancelled");
            } else {
                assert_eq!(finished["status"], "failed");
                assert!(finished["stderr"]
                    .as_str()
                    .unwrap()
                    .contains("remote command may still be running"));
            }
            let notices = bg::collect_completed(root.path(), &session).unwrap();
            assert_eq!(notices.len(), 1);
            assert!(notices[0].contains(id));
            assert!(bg::collect_completed(root.path(), &session)
                .unwrap()
                .is_empty());
        }
        assert_eq!(
            std::fs::read_to_string(ssh.with_extension("starts"))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_local_file_reaches_the_command_unchanged() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let ssh = dir.path().join("ssh");
        std::fs::write(&ssh, "#!/bin/sh\nexec cat > \"$0.received\"\n").unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.path().join("page.bin"), &bytes).unwrap();
        for (stdin, expected) in [
            (Some(open_stdin("page.bin", cwd).unwrap()), &bytes[..]),
            (None, &[][..]),
        ] {
            let result = RemoteCommand {
                ssh: ssh.clone(),
                profile: Profile {
                    name: "fixture".into(),
                    host: "localhost".into(),
                    ..Default::default()
                },
                command: "cat".into(),
                fresh: true,
                timeout_ms: 10_000,
                vault: None,
                stdin,
            }
            .execute(false)
            .await
            .unwrap();
            assert_eq!(result["success"], true, "{result}");
            let received = std::fs::read(ssh.with_extension("received")).unwrap();
            assert!(received == expected, "{} bytes", received.len());
        }
        for missing in ["absent", "."] {
            assert!(open_stdin(missing, cwd).is_err(), "{missing}");
        }
    }

    #[tokio::test]
    async fn a_file_that_read_refuses_is_not_sent() {
        use crate::permissions::rules::PermissionAction;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("key"), "secret").unwrap();
        let cwd = dir.path().to_str().unwrap().to_owned();
        let manager = crate::runtime::default_permissions();
        // Outside an engine session the session id is empty.
        manager.set_session_rules(
            "",
            [("Read".into(), PermissionAction::Deny)]
                .into_iter()
                .collect(),
        );
        super::super::path_scope::with_permissions(Some(manager), async move {
            let error = open_stdin("key", &cwd).unwrap_err().to_string();
            assert!(error.contains("was not sent"), "{error}");
        })
        .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn results_keep_exit_codes_partial_output_and_the_size_limit() {
        let shell = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            cmd
        };
        let failed = run(shell("echo out; echo err >&2; exit 3"), 10_000).await;
        let failed = failed.unwrap();
        assert_eq!(failed["stdout"], "out");
        assert_eq!(failed["stderr"], "err");
        assert_eq!(failed["exit_code"], 3);
        assert_eq!(failed["success"], false);

        let late = run(shell("echo first; exec sleep 30"), 1_000)
            .await
            .unwrap();
        assert_eq!(late["stdout"], "first");
        assert_eq!(late["timed_out"], true);

        let large = run(shell("head -c 200000 /dev/zero | tr '\\0' x"), 10_000).await;
        let large = large.unwrap();
        assert_eq!(large["stdout"].as_str().unwrap().len(), MAX_OUTPUT_BYTES);
        assert_eq!(large["stdout_truncated"], true);
        assert_eq!(large["success"], true);
    }
}
