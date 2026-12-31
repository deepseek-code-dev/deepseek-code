//! The Node tool: run a real JavaScript file with the host Node.js
//! executable, without a shell between the tool and the process.
use crate::services::background_sessions;
use crate::tools::background_shell::{self, Interaction};
use crate::tools::{sandbox, sync_runtime};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs::OpenOptions,
    io::Write as _,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tokio::process::Command;

mod playwright;
#[cfg(unix)]
mod saved;
#[cfg(unix)]
use saved::SavedLock;

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_ENV_KEYS: usize = 32;
const MAX_ENV_BYTES: usize = 16 * 1024;
const MAX_SAVE_COMPONENTS: usize = 9;
const MAX_SAVE_PATH: usize = 200;
const TEMP_PREFIX: &str = "dcl-node-";
const ENTRY_FILE: &str = "snippet.cjs";
const PRELOAD_FILE: &str = "preload.cjs";
/// A temporary snippet lies outside the project, so its own `require('./x')`
/// starts from the working directory, as in `node -e` and in `fs` calls. The
/// script itself stays untouched, and child processes do not inherit this.
const PRELOAD: &str = r"const path = require('node:path');
const Module = require('node:module');
const entry = path.join(__dirname, 'snippet.cjs');
const base = process.cwd();
const resolve = Module._resolveFilename;
Module._resolveFilename = function (request, parent, ...rest) {
  if (parent && parent.filename === entry && /^\.\.?([\\/]|$)/.test(request)) {
    request = path.resolve(base, request);
  }
  return resolve.call(this, request, parent, ...rest);
};
const own = process.execArgv.indexOf(__filename);
if (own > 0) process.execArgv.splice(own - 1, 2);
";
const DEFAULT_DESCRIPTION: &str = "Run Node";
const DEFAULT_EXECUTABLE: &str = if cfg!(windows) { "node.exe" } else { "node" };
const PUBLIC_FIELDS: [&str; 8] = [
    "code",
    "save_name",
    "env",
    "interpreter",
    "cwd",
    "timeout",
    "run_in_background",
    "description",
];

pub(crate) fn definition() -> super::ToolDefinition {
    super::ToolDefinition {
        summary: Some("Run JavaScript with the host Node.js runtime and workspace packages. Prefer Node for standalone inline Node.js snippets.".into()),
        name: "Node".into(),
        description: "Run JavaScript from a real file with the host Node.js executable. Use this tool for standalone Node.js snippets, Node APIs and installed project packages. Print results with `console.log`. Temporary snippets use CommonJS: put `await` inside an async function; a relative `require` starts from the working directory. To keep the source, pass a relative `save_name` ending in `.cjs`, `.mjs` or `.js` under the workspace `temp/` directory. Node uses the saved file's native module format. The working directory defaults to the session workspace and stdin is at EOF. `env` is applied before Node starts. Long runs can return a task ID for `TaskGet` and `TaskStop`. Use Bash for shell commands, script arguments, package-manager commands and Node CLI flags. Use ToolScript for bounded JavaScript that calls other tools. To test a local page, write one Playwright script for the whole check, including starting the server, and call `require('playwright-core')` directly: do not look for it first, because a failed load says what to do. For a website that needs the user's sign-in, use Browser.".into(),
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["code"],
            "properties": {
                "code": {
                    "type": "string",
                    "minLength": 1,
                    "description": "JavaScript source. Use console.log for output. Blank source is rejected."
                },
                "save_name": {
                    "type": "string",
                    "maxLength": 200,
                    "description": "Relative .cjs, .mjs or .js filename beneath <workspace>/temp. Parent directories are created and an existing regular file is replaced."
                },
                "env": {
                    "type": "object",
                    "maxProperties": 32,
                    "propertyNames": { "pattern": "^[A-Za-z_][A-Za-z0-9_]*$" },
                    "additionalProperties": { "type": "string" },
                    "description": "Child environment overrides, up to 16 KiB of keys and values together. NODE_PATH is merged. Inputs are visible in the transcript."
                },
                "interpreter": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Absolute path to a Node executable or a single executable name on the host PATH."
                },
                "cwd": {
                    "type": "string",
                    "description": "Existing working directory in the workspace or an allowed directory. Relative paths resolve against the session workspace."
                },
                "timeout": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 600000,
                    "description": "Foreground wait in milliseconds, default 120000. For an explicit background task this is an optional execution deadline."
                },
                "run_in_background": {
                    "type": "boolean",
                    "default": false,
                    "description": "Start a managed task immediately and return its task ID."
                },
                "description": {
                    "type": "string",
                    "description": super::SCRIPT_LABEL_DESCRIPTION
                }
            }
        }),
    }
}

pub(crate) fn execute_blocking(input: Value, cwd: &str) -> Result<Value> {
    let cwd = cwd.to_owned();
    sync_runtime::run(async move { execute(input, &cwd).await })
}

pub(crate) async fn execute(input: Value, cwd: &str) -> Result<Value> {
    validate_fields(&input, true)?;
    let code = input
        .get("code")
        .and_then(Value::as_str)
        .context("Node requires a string `code` field.")?;
    ensure!(
        !code.trim().is_empty(),
        "Node requires nonblank JavaScript source in `code`."
    );
    let save_name = parse_save_name(&input)?;
    let env = parse_env(&input)?;
    let interpreter_arg =
        optional_string(&input, "interpreter", "Node interpreter must be a string.")?;
    let background = parse_background(&input)?;
    let timeout = parse_timeout(&input, background)?;
    let description = optional_string(&input, "description", "Node description must be a string.")?
        .map(str::trim)
        .filter(|description| !description.is_empty());

    let workspace = Path::new(cwd);
    ensure!(
        workspace.is_dir(),
        "Node working directory does not exist: {cwd}"
    );
    let workdir = resolve_workdir(&input, workspace, cwd)?;
    let interpreter = resolve_interpreter(interpreter_arg)?;
    let interpreter_changed = interpreter_arg
        .is_some_and(|requested| path_key(Path::new(requested)) != path_key(&interpreter.program));
    let policy = input.get("__sandbox").filter(|value| value.is_object());

    let saved_plan = match &save_name {
        Some(relative) => Some(plan_saved_target(workspace, relative)?),
        None => None,
    };
    let mut temporary = None;
    let script = match &saved_plan {
        Some(plan) => plan.root.join(&plan.relative),
        None => {
            let mut builder = tempfile::Builder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o700));
            }
            let directory = builder
                .prefix(TEMP_PREFIX)
                .tempdir()
                .context("Creating a private temporary directory for the Node snippet")?;
            std::fs::write(directory.path().join(PRELOAD_FILE), PRELOAD)
                .context("Cannot write the Node snippet's loader")?;
            let path = directory.path().join(ENTRY_FILE);
            temporary = Some(directory);
            path
        }
    };

    let (command, placeholders) =
        build_command(policy, &interpreter, &script, &workdir, workspace, &env)?;

    let synthetic = format!("{} {}", interpreter.program.display(), script.display());
    if !super::path_scope::bypass_permissions()
        && !super::path_scope::approved_auto_command(&synthetic)
        && super::is_dangerous_command(&synthetic)
    {
        return Ok(json!({
            "error": "Command blocked by security filter: dangerous command detected",
            "is_error": true,
            "blocked": true
        }));
    }

    // The host writes a saved script itself, so check the effective sandbox
    // policy again here: a read-only workspace must leave the target alone.
    let mut saved_target = None;
    let saved_lock = match &saved_plan {
        Some(plan) => {
            ensure_save_allowed(policy, plan)?;
            if let Some(policy) = policy {
                ensure!(
                    sandbox::available_backend(policy).is_some(),
                    "Node cannot save the script: the configured sandbox could not start."
                );
            }
            let lock = SavedLock::acquire(plan)?;
            lock.write_script(plan, code)?;
            saved_target = Some(script.clone());
            Some(lock)
        }
        None => {
            let mut options = OpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options
                .write(true)
                .create_new(true)
                .open(&script)
                .and_then(|mut file| file.write_all(code.as_bytes()))
                .with_context(|| format!("Cannot write the Node snippet {}", script.display()))?;
            None
        }
    };

    let label = description
        .map(str::to_owned)
        .or_else(|| {
            save_name
                .as_ref()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| DEFAULT_DESCRIPTION.to_owned());

    let resources = NodeResources {
        _temporary: temporary,
        _lock: saved_lock,
        _sandbox: placeholders,
    };
    let guard = resources.into_guard();
    let result = if background {
        background_shell::start(
            command,
            timeout,
            "node",
            &label,
            &label,
            guard,
            Interaction::None,
        )
    } else {
        let filtered = policy.filter(|p| p["network_rules"].is_object());
        let mark = filtered.map(sandbox::blocked_mark);
        let mut result = background_shell::run_foreground(
            command,
            timeout.unwrap_or(Duration::from_millis(DEFAULT_TIMEOUT_MS)),
            "node",
            &label,
            &label,
            guard,
        )
        .await?;
        if let (Some(policy), Some(mark)) = (filtered, mark) {
            sandbox::annotate_blocked_hosts(policy, mark, &mut result);
        }
        Ok(result)
    };
    let mut result = result?;
    if let Some(hint) = result["stderr"].as_str().and_then(|stderr| {
        playwright::hint(stderr, &playwright::global_modules(&interpreter.program))
    }) {
        result["hint"] = json!(hint);
    }
    result["interpreter"] = json!(display_script_path(&interpreter.program).to_string_lossy());
    result["interpreter_source"] = json!(interpreter.source);
    result["interpreter_changed"] = json!(interpreter_changed);
    if let Some(requested) = interpreter_arg {
        result["interpreter_requested"] = json!(requested);
    }
    result["script_saved"] = json!(saved_plan.is_some());
    if let Some(target) = &saved_target {
        let path = display_script_path(&target.canonicalize().unwrap_or_else(|_| target.clone()));
        result["script_path"] = json!(path.to_string_lossy());
    }
    Ok(result)
}

/// Model input is checked before the host adds a sandbox policy.
pub(crate) fn validate_public_input(input: &Value) -> Result<()> {
    validate_fields(input, false)
}

fn validate_fields(input: &Value, host_input: bool) -> Result<()> {
    let object = input
        .as_object()
        .context("Node input must be a JSON object.")?;
    for key in object.keys() {
        if PUBLIC_FIELDS.contains(&key.as_str()) {
            continue;
        }
        if host_input && key == "__sandbox" {
            continue;
        }
        match key.as_str() {
            "dangerouslyDisableSandbox" => bail!(
                "Node does not accept `dangerouslyDisableSandbox`; disable the sandbox through settings instead."
            ),
            "command" | "args" | "shell" | "conda" => bail!(
                "Node does not accept `{key}`. Put JavaScript in `code` and select the runtime with `interpreter`."
            ),
            _ => bail!("Node does not accept the field `{key}`."),
        }
    }
    Ok(())
}

fn optional_string<'a>(input: &'a Value, key: &str, message: &str) -> Result<Option<&'a str>> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => bail!("{message}"),
    }
}

fn parse_background(input: &Value) -> Result<bool> {
    match input
        .get("run_in_background")
        .filter(|value| !value.is_null())
    {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => bail!("Node run_in_background must be a boolean."),
    }
}

fn parse_timeout(input: &Value, background: bool) -> Result<Option<Duration>> {
    match input.get("timeout").filter(|value| !value.is_null()) {
        None if background => Ok(None),
        None => Ok(Some(Duration::from_millis(DEFAULT_TIMEOUT_MS))),
        Some(value) => {
            let millis = value
                .as_u64()
                .filter(|millis| (1..=MAX_TIMEOUT_MS).contains(millis))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Node timeout must be an integer between 1 and 600000 milliseconds."
                    )
                })?;
            Ok(Some(Duration::from_millis(millis)))
        }
    }
}

fn resolve_workdir(input: &Value, workspace: &Path, cwd: &str) -> Result<PathBuf> {
    let Some(value) = optional_string(input, "cwd", "Node cwd must be a string.")? else {
        return Ok(workspace.to_path_buf());
    };
    let value = value.trim();
    if value.is_empty() {
        return Ok(workspace.to_path_buf());
    }
    ensure!(!value.contains('\0'), "Node cwd cannot contain a NUL byte.");
    let path = if Path::new(value).is_absolute() {
        PathBuf::from(value)
    } else {
        workspace.join(value)
    };
    ensure!(path.is_dir(), "Node cwd does not exist: {}", path.display());
    ensure!(
        super::is_path_allowed(&path, cwd),
        "Node cwd is outside the allowed paths: {}",
        path.display()
    );
    Ok(path)
}

fn parse_env(input: &Value) -> Result<Vec<(String, String)>> {
    let Some(value) = input.get("env").filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let Some(object) = value.as_object() else {
        bail!("Node env must be an object of string values.");
    };
    ensure!(
        object.len() <= MAX_ENV_KEYS,
        "Node env allows at most 32 variables and 16 KiB."
    );
    let mut total = 0usize;
    let mut env: Vec<(String, String)> = Vec::new();
    for (key, value) in object {
        let Some(value) = value.as_str() else {
            bail!("Node env must be an object of string values.");
        };
        ensure!(
            valid_env_key(key),
            "Node env key must match [A-Za-z_][A-Za-z0-9_]*: {key}"
        );
        ensure!(
            !reserved_env(key),
            "Node env cannot set host-reserved variable: {key}"
        );
        ensure!(
            !value.contains('\0'),
            "Node env value cannot contain a NUL byte: {key}"
        );
        total = total.saturating_add(key.len()).saturating_add(value.len());
        ensure!(
            total <= MAX_ENV_BYTES,
            "Node env allows at most 32 variables and 16 KiB."
        );
        if cfg!(windows) {
            if let Some(existing) = env
                .iter_mut()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
            {
                existing.0 = key.clone();
                existing.1 = value.to_owned();
                continue;
            }
        }
        env.push((key.clone(), value.to_owned()));
    }
    Ok(env)
}

fn valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn reserved_env(key: &str) -> bool {
    background_sessions::INTERNAL_ENV.iter().any(|name| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(key)
        } else {
            *name == key
        }
    })
}

fn parse_save_name(input: &Value) -> Result<Option<PathBuf>> {
    let Some(name) = optional_string(input, "save_name", "Node save_name must be a string.")?
    else {
        return Ok(None);
    };
    let message = "Node save_name must be a relative .cjs, .mjs or .js path under temp/.";
    ensure!(name == name.trim(), "{message}");
    ensure!(!name.is_empty() && name.len() <= MAX_SAVE_PATH, "{message}");
    let parts: Vec<&str> = name.split(['/', '\\']).collect();
    ensure!(
        !parts
            .iter()
            .any(|part| part.is_empty() || matches!(*part, "." | "..")),
        "{message}"
    );
    ensure!(parts.len() <= MAX_SAVE_COMPONENTS, "{message}");
    ensure!(parts.iter().all(|part| safe_component(part)), "{message}");
    let file = parts.last().copied().unwrap_or_default();
    ensure!(supported_script_name(file), "{message}");
    Ok(Some(parts.into_iter().map(OsString::from).collect()))
}

/// A name that is portable to the platforms dcl runs on: no control or
/// Windows-special characters, no trailing dot or space, and no reserved
/// device name.
fn safe_component(part: &str) -> bool {
    if part.is_empty() || matches!(part, "." | "..") {
        return false;
    }
    if part
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    if part.ends_with('.') || part.ends_with(' ') {
        return false;
    }
    let stem = part.split('.').next().unwrap_or(part).trim_end_matches(' ');
    !matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn supported_script_name(file: &str) -> bool {
    let Some((stem, extension)) = file.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && matches!(extension, "cjs" | "mjs" | "js")
}

#[derive(Debug)]
struct SavedPlan {
    workspace: PathBuf,
    root: PathBuf,
    relative: PathBuf,
}

fn plan_saved_target(workspace: &Path, relative: &Path) -> Result<SavedPlan> {
    ensure!(
        relative
            .components()
            .all(|component| matches!(component, Component::Normal(_))),
        "Node save_name must be a relative path under temp/."
    );
    let workspace = workspace
        .canonicalize()
        .with_context(|| format!("Cannot resolve {}", workspace.display()))?;
    let root = workspace.join("temp");
    match std::fs::symlink_metadata(&root) {
        Ok(metadata) => {
            ensure!(
                !is_link_or_reparse(&metadata),
                "Node save_name root is a symlink or reparse point: {}",
                root.display()
            );
            ensure!(
                metadata.is_dir(),
                "Node save_name root is not a directory: {}",
                root.display()
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot inspect {}", root.display()))
        }
    }
    let mut current = root.clone();
    let names: Vec<&OsStr> = relative.iter().collect();
    for (index, name) in names.iter().enumerate() {
        current.push(*name);
        let last = index + 1 == names.len();
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                ensure!(
                    !is_link_or_reparse(&metadata),
                    "Node save_name target is a symlink or reparse point: {}",
                    current.display()
                );
                if last {
                    ensure!(
                        metadata.is_file(),
                        "Node save_name target is not a regular file: {}",
                        current.display()
                    );
                } else {
                    ensure!(
                        metadata.is_dir(),
                        "Node save_name path is not a directory: {}",
                        current.display()
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect {}", current.display()))
            }
        }
    }
    Ok(SavedPlan {
        workspace,
        root,
        relative: relative.to_path_buf(),
    })
}

/// Create the intermediate directories and verify every component again: a
/// symlink introduced after planning must still be refused.
#[cfg(not(unix))]
fn materialize_saved_target(plan: &SavedPlan) -> Result<PathBuf> {
    std::fs::create_dir_all(&plan.root)
        .with_context(|| format!("Cannot create {}", plan.root.display()))?;
    let root = plan
        .root
        .canonicalize()
        .with_context(|| format!("Cannot resolve {}", plan.root.display()))?;
    ensure!(
        root.starts_with(&plan.workspace),
        "Node save_name must stay under the workspace temp directory."
    );
    let mut current = root.clone();
    let names: Vec<&OsStr> = plan.relative.iter().collect();
    for (index, name) in names.iter().enumerate() {
        current.push(*name);
        let last = index + 1 == names.len();
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                ensure!(
                    !is_link_or_reparse(&metadata),
                    "Node save_name target is a symlink or reparse point: {}",
                    current.display()
                );
                if last {
                    ensure!(
                        metadata.is_file(),
                        "Node save_name target is not a regular file: {}",
                        current.display()
                    );
                } else {
                    ensure!(
                        metadata.is_dir(),
                        "Node save_name path is not a directory: {}",
                        current.display()
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !last => {
                std::fs::create_dir(&current)
                    .with_context(|| format!("Cannot create {}", current.display()))?;
                let canonical = current
                    .canonicalize()
                    .with_context(|| format!("Cannot resolve {}", current.display()))?;
                ensure!(
                    canonical.starts_with(&root),
                    "Node save_name must stay under {}.",
                    root.display()
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect {}", current.display()))
            }
        }
    }
    Ok(current)
}

#[cfg(not(unix))]
fn verify_saved_target(plan: &SavedPlan, target: &Path) -> Result<()> {
    let root = plan
        .root
        .canonicalize()
        .with_context(|| format!("Cannot resolve {}", plan.root.display()))?;
    ensure!(
        target.starts_with(&root),
        "Node save_name must stay under {}.",
        root.display()
    );
    let mut current = root.clone();
    let names: Vec<&OsStr> = plan.relative.iter().collect();
    for (index, name) in names.iter().enumerate() {
        current.push(*name);
        let last = index + 1 == names.len();
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) => {
                ensure!(
                    !is_link_or_reparse(&metadata),
                    "Node save_name target is a symlink or reparse point: {}",
                    current.display()
                );
                if last {
                    ensure!(
                        metadata.is_file(),
                        "Node save_name target is not a regular file: {}",
                        current.display()
                    );
                } else {
                    ensure!(
                        metadata.is_dir(),
                        "Node save_name path is not a directory: {}",
                        current.display()
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect {}", current.display()))
            }
        }
    }
    let parent = target
        .parent()
        .context("Node save_name has no parent directory.")?;
    let parent = parent
        .canonicalize()
        .with_context(|| format!("Cannot resolve {}", parent.display()))?;
    ensure!(
        parent.starts_with(&root),
        "Node save_name must stay under {}.",
        root.display()
    );
    Ok(())
}

fn is_link_or_reparse(metadata: &std::fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Replace the destination with one complete file. The temporary file lives in
/// the same directory, so the rename replaces the target atomically.
#[cfg(not(unix))]
fn write_script_atomically(target: &Path, code: &str) -> Result<()> {
    let parent = target
        .parent()
        .context("Node save_name has no parent directory.")?;
    let name = target
        .file_name()
        .context("Node save_name has no file name.")?
        .to_string_lossy();
    let temporary = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4()));
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)
        .and_then(|mut file| file.write_all(code.as_bytes()))
        .with_context(|| format!("Cannot write the Node script {}", temporary.display()))?;
    match std::fs::rename(&temporary, target) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            Err(error)
                .with_context(|| format!("Cannot replace the Node script {}", target.display()))
        }
    }
}

#[cfg(not(unix))]
struct SavedLock {
    path: PathBuf,
    target: PathBuf,
}

#[cfg(not(unix))]
impl Drop for SavedLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(not(unix))]
impl SavedLock {
    fn acquire(plan: &SavedPlan) -> Result<Self> {
        let target = materialize_saved_target(plan)?;
        let name = target
            .file_name()
            .context("Node save_name has no file name.")?;
        let path = target.with_file_name(format!(".{}.dcl-node.lock", name.to_string_lossy()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => Ok(Self { path, target }),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                bail!(
                    "Node save_name target is busy: another dcl run is writing {}. Retry after it finishes.",
                    target.display()
                );
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("Cannot reserve the Node save target {}", target.display())
                })
            }
        }
    }

    fn write_script(&self, plan: &SavedPlan, code: &str) -> Result<()> {
        verify_saved_target(plan, &self.target)?;
        write_script_atomically(&self.target, code)
    }
}

#[derive(Debug)]
struct ResolvedInterpreter {
    program: PathBuf,
    source: &'static str,
}

/// Resolve the explicit `interpreter`, or the host `node` on PATH. Resolution
/// uses the host PATH before any per-call `env.PATH` is applied.
fn resolve_interpreter(requested: Option<&str>) -> Result<ResolvedInterpreter> {
    match requested {
        Some(value) => {
            ensure!(
                !value.trim().is_empty(),
                "Node interpreter cannot be empty."
            );
            ensure!(
                !value.chars().any(char::is_control),
                "Node interpreter cannot contain control characters."
            );
            let path = Path::new(value);
            let program = if path.is_absolute() {
                ensure!(
                    !is_command_shim(path),
                    "Node interpreter must be a native executable, not a .cmd/.bat wrapper: {value}"
                );
                executable_program(path).with_context(|| {
                    format!("Node interpreter not found or not executable: {value}")
                })?
            } else {
                ensure!(
                    !value.contains(['/', '\\']),
                    "Node interpreter must be an absolute path or a single executable name on PATH: {value}"
                );
                ensure!(
                    !value.contains(':'),
                    "Node interpreter must be an absolute path or a single executable name on PATH: {value}"
                );
                ensure!(
                    !value.chars().any(char::is_whitespace),
                    "Node interpreter must be a single executable name without flags: {value}"
                );
                ensure!(
                    !is_command_shim(path),
                    "Node interpreter must be a native executable, not a .cmd/.bat wrapper: {value}"
                );
                find_executable(value, std::env::var_os("PATH").as_deref()).with_context(
                    || {
                        format!(
                            "Node interpreter `{value}` was not found on PATH. Pass an absolute path to the Node executable or a program name on PATH."
                        )
                    },
                )?
            };
            Ok(ResolvedInterpreter {
                program,
                source: "parameter",
            })
        }
        None => {
            let program = find_executable(
                DEFAULT_EXECUTABLE,
                std::env::var_os("PATH").as_deref(),
            )
            .with_context(|| {
                format!(
                    "Node.js executable `{DEFAULT_EXECUTABLE}` was not found on PATH. Install Node.js, activate a version manager on the launcher's PATH, or pass `interpreter` with an absolute path to the Node executable."
                )
            })?;
            Ok(ResolvedInterpreter {
                program,
                source: "PATH",
            })
        }
    }
}

fn find_executable(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let path = path?;
    std::env::split_paths(path).find_map(|directory| {
        executable_candidates(name)
            .into_iter()
            .find_map(|candidate| executable_program(&directory.join(candidate)))
    })
}

fn executable_candidates(name: &str) -> Vec<String> {
    if is_command_shim(Path::new(name)) {
        return Vec::new();
    }
    let lower = name.to_ascii_lowercase();
    if cfg!(windows) {
        if lower.ends_with(".exe") {
            vec![name.to_owned()]
        } else {
            vec![format!("{name}.exe")]
        }
    } else {
        vec![name.to_owned()]
    }
}

fn is_command_shim(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
        })
}

fn executable_program(path: &Path) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(path).ok()?;
    executable_file(&canonical).then_some(canonical)
}

fn executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Merge CommonJS search paths in contract order: the effective cwd, its
/// ancestors up to the workspace, the workspace itself, requested `NODE_PATH`,
/// then the inherited one. ESM ignores this variable.
fn merged_node_path(
    workspace: &Path,
    workdir: &Path,
    env: &[(String, String)],
    inherited: Option<&OsStr>,
) -> Result<OsString> {
    let workspace = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let workdir = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |path: PathBuf| {
        if path.as_os_str().is_empty() {
            return;
        }
        if seen.insert(path_key(&path)) {
            paths.push(path);
        }
    };
    push(workdir.join("node_modules"));
    if workdir.starts_with(&workspace) {
        let mut current = workdir.parent();
        while let Some(directory) = current {
            if !directory.starts_with(&workspace) {
                break;
            }
            push(directory.join("node_modules"));
            if directory == workspace {
                break;
            }
            current = directory.parent();
        }
    }
    push(workspace.join("node_modules"));
    let requested = env
        .iter()
        .rev()
        .find(|(key, _)| env_key_is(key, "NODE_PATH"))
        .map(|(_, value)| value.as_str());
    for source in [requested, inherited.and_then(OsStr::to_str)] {
        if let Some(source) = source {
            for path in std::env::split_paths(source) {
                push(path);
            }
        }
    }
    drop(push);
    Ok(std::env::join_paths(paths)?)
}

fn env_key_is(key: &str, expected: &str) -> bool {
    if cfg!(windows) {
        key.eq_ignore_ascii_case(expected)
    } else {
        key == expected
    }
}

fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    };
    text.trim_end_matches('/').to_owned()
}

fn display_script_path(path: &Path) -> PathBuf {
    // `canonicalize` returns a verbatim `\\?\` path on Windows. Node accepts
    // it, but the model preview should stay an ordinary absolute path.
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(stripped) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

/// The command and the sandbox placeholders that must outlive its process.
fn build_command(
    policy: Option<&Value>,
    interpreter: &ResolvedInterpreter,
    script: &Path,
    workdir: &Path,
    workspace: &Path,
    env: &[(String, String)],
) -> Result<(Command, Option<sandbox::Placeholders>)> {
    let inherited = std::env::var_os("NODE_PATH");
    let mut node_path = merged_node_path(workspace, workdir, env, inherited.as_deref())?;
    // Last, so that a project's own packages always win.
    let global = playwright::global_modules(&interpreter.program);
    if !global.is_empty() {
        let known = std::env::split_paths(&node_path).collect::<Vec<_>>();
        node_path = std::env::join_paths(known.into_iter().chain(global))?;
    }
    let mut placeholders = sandbox::Placeholders::default();
    let mut command = match policy {
        Some(policy) => {
            // `/usr/bin/env` runs inside the sandbox and applies the child
            // environment there, so the wrapper process itself never starts
            // with user-selected loader or path variables.
            let filtered = policy["network_rules"].is_object();
            let (program, args, held) = sandbox::wrap(policy, "/usr/bin/env")?;
            placeholders = held;
            let mut command = Command::new(program);
            command.args(args);
            sandbox::harden(&mut command, policy);
            for (key, value) in env {
                if env_key_is(key, "NODE_PATH") || (filtered && proxy_env_key(key)) {
                    continue;
                }
                command.arg(format!("{key}={value}"));
            }
            command.arg(format!("NODE_PATH={}", node_path.to_string_lossy()));
            command.arg(&interpreter.program);
            command
        }
        None => {
            let mut command = Command::new(&interpreter.program);
            for (key, value) in env {
                command.env(key, value);
            }
            command.env("NODE_PATH", &node_path);
            command
        }
    };
    let preload = script.with_file_name(PRELOAD_FILE);
    if script.ends_with(ENTRY_FILE) && preload.is_file() {
        command.arg("--require").arg(preload);
    }
    command.arg(script);
    command.current_dir(workdir).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    background_sessions::strip_internal_env(&mut command);
    let placeholders = (!placeholders.is_empty()).then_some(placeholders);
    Ok((command, placeholders))
}

/// Proxy variables the sandbox installs itself; a requested value must not
/// replace the filtered bridge's routing.
fn proxy_env_key(key: &str) -> bool {
    [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
    ]
    .iter()
    .any(|name| env_key_is(key, name))
}

struct NodeResources {
    _temporary: Option<tempfile::TempDir>,
    _lock: Option<SavedLock>,
    _sandbox: Option<sandbox::Placeholders>,
}

impl NodeResources {
    fn into_guard(self) -> Option<crate::services::wsl::Guard> {
        if self._temporary.is_none() && self._lock.is_none() && self._sandbox.is_none() {
            None
        } else {
            Some(crate::services::wsl::Guard::holding(self))
        }
    }
}

/// Refuse the host-side write when the attached sandbox policy keeps the
/// destination read-only. An unsaved snippet has no such write.
fn ensure_save_allowed(policy: Option<&Value>, plan: &SavedPlan) -> Result<()> {
    let Some(policy) = policy else {
        return Ok(());
    };
    let target = plan.root.join(&plan.relative);
    let scoped = canonical_scope(&target);
    let writable: Vec<PathBuf> = policy["writable"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|path| std::fs::canonicalize(path).ok())
        .collect();
    // A workspace can itself be inside the writable system temp directory.
    // Scratch space for an ephemeral script does not authorize a host save.
    ensure!(
        policy["mode"] != "read-only" && writable.iter().any(|root| scoped.starts_with(root)),
        "The sandbox keeps {} read-only. Omit save_name to run a temporary snippet, or allow writes in the sandbox settings.",
        target.display()
    );
    for protected in policy["protected"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        ensure!(
            !scoped.starts_with(canonical_scope(Path::new(protected))),
            "The sandbox keeps {} read-only (protected path). Omit save_name to run a temporary snippet, or allow writes in the sandbox settings.",
            target.display()
        );
    }
    Ok(())
}

fn canonical_scope(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    let mut suffix = PathBuf::new();
    loop {
        if let Ok(canonical) = current.canonicalize() {
            return canonical.join(suffix);
        }
        let Some(name) = current.file_name() else {
            return path.to_path_buf();
        };
        suffix = PathBuf::from(name).join(suffix);
        let Some(parent) = current.parent() else {
            return path.to_path_buf();
        };
        current = parent.to_path_buf();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_executable(directory: &Path, name: &str) -> PathBuf {
        let path = directory.join(name);
        std::fs::write(&path, b"fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    fn node_available() -> bool {
        resolve_interpreter(None).is_ok()
    }

    #[test]
    fn definition_matches_the_public_contract() {
        let definition = definition();
        assert_eq!(definition.name, "Node");
        assert!(
            definition
                .summary
                .as_deref()
                .unwrap_or_default()
                .contains("Prefer Node"),
            "{:?}",
            definition.summary
        );
        assert!(definition.description.contains("CommonJS"));
        let schema = &definition.input_schema;
        assert_eq!(schema["required"], json!(["code"]));
        assert_eq!(schema["additionalProperties"], Value::Bool(false));
        assert_eq!(schema["properties"]["code"]["minLength"], json!(1));
        assert_eq!(schema["properties"]["save_name"]["maxLength"], json!(200));
        assert_eq!(schema["properties"]["interpreter"]["minLength"], json!(1));
        assert_eq!(schema["properties"]["env"]["maxProperties"], json!(32));
        assert_eq!(
            schema["properties"]["env"]["propertyNames"]["pattern"],
            json!("^[A-Za-z_][A-Za-z0-9_]*$")
        );
        assert_eq!(
            schema["properties"]["env"]["additionalProperties"]["type"],
            json!("string")
        );
        assert_eq!(schema["properties"]["timeout"]["type"], json!("integer"));
        assert_eq!(schema["properties"]["timeout"]["minimum"], json!(1));
        assert_eq!(schema["properties"]["timeout"]["maximum"], json!(600000));
        assert_eq!(
            schema["properties"]["run_in_background"]["default"],
            json!(false)
        );
        assert_eq!(schema["properties"].as_object().unwrap().len(), 8);
        assert!(!crate::services::customization::is_core_tool("Node"));
        assert_eq!(
            crate::services::customization::default_loading("Node"),
            crate::services::customization::ToolLoading {
                enabled: false,
                on_demand: true
            }
        );
    }

    #[test]
    fn explicit_interpreter_accepts_absolute_paths_with_spaces_and_rejects_commands() {
        let directory = tempfile::tempdir().unwrap();
        let spaced = directory.path().join("node path");
        std::fs::create_dir_all(&spaced).unwrap();
        let node = fixture_executable(&spaced, if cfg!(windows) { "node.exe" } else { "node" });
        let resolved = resolve_requested_interpreter_for_test(node.to_str().unwrap()).unwrap();
        assert_eq!(resolved.program, node.canonicalize().unwrap());
        assert_eq!(resolved.source, "parameter");

        for value in ["./node", "bin/node", "node --experimental", "node\t-x"] {
            assert!(
                resolve_requested_interpreter_for_test(value).is_err(),
                "{value}"
            );
        }
        let missing = resolve_requested_interpreter_for_test("/definitely/missing/node")
            .unwrap_err()
            .to_string();
        assert!(missing.contains("/definitely/missing/node"), "{missing}");
        let shim = spaced.join("node.cmd");
        std::fs::write(&shim, b"fixture").unwrap();
        assert!(resolve_requested_interpreter_for_test(shim.to_str().unwrap()).is_err());
    }

    fn resolve_requested_interpreter_for_test(value: &str) -> Result<ResolvedInterpreter> {
        resolve_interpreter(Some(value))
    }

    #[test]
    fn path_resolution_requires_an_executable_and_skips_command_shims() {
        let directory = tempfile::tempdir().unwrap();
        let node = directory
            .path()
            .join(if cfg!(windows) { "node.exe" } else { "node" });
        std::fs::write(&node, b"fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let path = std::env::join_paths([directory.path()]).unwrap();
        if cfg!(unix) {
            assert!(find_executable(DEFAULT_EXECUTABLE, Some(&path)).is_none());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        assert_eq!(
            find_executable(DEFAULT_EXECUTABLE, Some(&path)).unwrap(),
            node.canonicalize().unwrap()
        );

        #[cfg(windows)]
        {
            let shims = tempfile::tempdir().unwrap();
            std::fs::write(shims.path().join("node.cmd"), b"fixture").unwrap();
            let shim_path = std::env::join_paths([shims.path()]).unwrap();
            assert!(find_executable("node", Some(&shim_path)).is_none());
        }
    }

    #[test]
    fn save_names_allow_scripts_under_temp_and_reject_escapes() {
        for name in ["a.cjs", "scripts/b.mjs", "deep/one.js", "a\\b/c.mjs"] {
            assert!(
                parse_save_name(&json!({ "save_name": name }))
                    .unwrap()
                    .is_some(),
                "{name}"
            );
        }
        let too_long = format!("{}.js", "a".repeat(198));
        let too_deep = "1/2/3/4/5/6/7/8/9/x.js";
        for name in [
            "/absolute.js",
            " a.js",
            "a.js ",
            "../escape.js",
            "./dot.js",
            "a/./b.js",
            "a//b.js",
            "a/../b.js",
            "notes.py",
            "notes.txt",
            ".js",
            "a",
            "C:/x.js",
            "CON.js",
            "nul.mjs",
            "a:b.js",
            "trailing. ",
            too_deep,
            too_long.as_str(),
        ] {
            assert!(
                parse_save_name(&json!({ "save_name": name })).is_err(),
                "{name}"
            );
        }
        assert!(parse_save_name(&json!({ "save_name": 3 })).is_err());
        assert!(parse_save_name(&json!({ "save_name": null }))
            .unwrap()
            .is_none());
    }

    #[test]
    fn saved_targets_stay_under_temp_and_refuse_links_and_directories() {
        let workspace = tempfile::tempdir().unwrap();
        let plan = plan_saved_target(workspace.path(), Path::new("nested/kept.cjs")).unwrap();
        let target = plan.root.join(&plan.relative);
        let lock = SavedLock::acquire(&plan).unwrap();
        assert!(target.starts_with(plan.root.canonicalize().unwrap()));
        std::fs::write(&target, "old").unwrap();
        lock.write_script(&plan, "new").unwrap();
        drop(lock);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(
            std::fs::read_dir(target.parent().unwrap()).unwrap().count(),
            1
        );

        let directory_target = plan.root.join("dir.cjs");
        std::fs::create_dir_all(&directory_target).unwrap();
        let error = plan_saved_target(workspace.path(), Path::new("dir.cjs"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("not a regular file"), "{error}");

        let root_file = workspace.path().join("temp/root.cjs");
        std::fs::write(&root_file, "old").unwrap();
        let plan = plan_saved_target(workspace.path(), Path::new("root.cjs")).unwrap();
        let _lock = SavedLock::acquire(&plan).unwrap();
        assert_eq!(std::fs::read_to_string(&root_file).unwrap(), "old");

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = tempfile::tempdir().unwrap();
            let outside_file = outside.path().join("outside.js");
            std::fs::write(&outside_file, "outside").unwrap();
            let link = plan.root.join("link.cjs");
            symlink(&outside_file, &link).unwrap();
            let error = plan_saved_target(workspace.path(), Path::new("link.cjs"))
                .unwrap_err()
                .to_string();
            assert!(error.contains("symlink"), "{error}");
            assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "outside");

            let link_directory = plan.root.join("linkdir");
            symlink(outside.path(), &link_directory).unwrap();
            let error = plan_saved_target(workspace.path(), Path::new("linkdir/x.cjs"))
                .unwrap_err()
                .to_string();
            assert!(error.contains("symlink"), "{error}");
            assert!(!outside.path().join("x.cjs").exists());
        }
    }

    #[test]
    fn environment_validation_rejects_bad_keys_reserved_names_and_oversized_values() {
        assert!(parse_env(&json!({"env": {"1BAD": "x"}})).is_err());
        assert!(parse_env(&json!({"env": {"A": 1}})).is_err());
        assert!(parse_env(&json!({
            "env": {"DEEPSEEK_CODE_BACKGROUND_TOKEN": "x"}
        }))
        .is_err());
        assert!(parse_env(&json!({"env": {"A": "x\0y"}})).is_err());
        let many = (0..33)
            .map(|index| (format!("K{index}"), json!("x")))
            .collect::<serde_json::Map<_, _>>();
        assert!(parse_env(&json!({"env": many})).is_err());
        assert!(parse_env(&json!({"env": {"BIG": "x".repeat(MAX_ENV_BYTES)}})).is_err());
        assert_eq!(
            parse_env(&json!({"env": {"NODE_PATH": "/modules"}})).unwrap(),
            [("NODE_PATH".to_owned(), "/modules".to_owned())]
        );
    }

    #[test]
    fn node_path_is_merged_in_order_without_duplicates() {
        let base = tempfile::tempdir().unwrap();
        let workspace = base.path().join("ws");
        let app = workspace.join("packages/app");
        for directory in [
            app.join("node_modules"),
            workspace.join("packages/node_modules"),
            workspace.join("node_modules"),
            base.path().join("requested"),
            base.path().join("inherited"),
        ] {
            std::fs::create_dir_all(directory).unwrap();
        }
        let requested = std::env::join_paths([
            app.join("node_modules"),
            base.path().join("requested"),
            PathBuf::from(""),
        ])
        .unwrap();
        let inherited = std::env::join_paths([base.path().join("inherited")]).unwrap();
        let env = vec![(
            "NODE_PATH".to_owned(),
            requested.to_string_lossy().into_owned(),
        )];
        let merged = merged_node_path(&workspace, &app, &env, Some(inherited.as_os_str())).unwrap();
        let paths: Vec<PathBuf> = std::env::split_paths(&merged).map(PathBuf::from).collect();
        let canonical = |path: PathBuf| path.canonicalize().unwrap();
        assert_eq!(
            paths,
            [
                canonical(app.join("node_modules")),
                canonical(workspace.join("packages/node_modules")),
                canonical(workspace.join("node_modules")),
                canonical(base.path().join("requested")),
                canonical(base.path().join("inherited")),
            ]
        );

        let outside = base.path().join("outside");
        std::fs::create_dir_all(outside.join("node_modules")).unwrap();
        let merged = merged_node_path(&workspace, &outside, &[], None).unwrap();
        let paths: Vec<PathBuf> = std::env::split_paths(&merged).map(PathBuf::from).collect();
        assert_eq!(
            paths,
            [
                canonical(outside.join("node_modules")),
                canonical(workspace.join("node_modules")),
            ]
        );
    }

    #[test]
    fn timeout_is_bounded_and_background_is_optional() {
        assert_eq!(
            parse_timeout(&json!({}), false).unwrap(),
            Some(Duration::from_millis(120_000))
        );
        assert_eq!(parse_timeout(&json!({}), true).unwrap(), None);
        assert_eq!(
            parse_timeout(&json!({"timeout": 5}), false).unwrap(),
            Some(Duration::from_millis(5))
        );
        for timeout in [json!(0), json!(600_001), json!(1.5), json!("1000")] {
            assert!(parse_timeout(&json!({ "timeout": timeout }), false).is_err());
        }
    }

    #[tokio::test]
    async fn private_and_prohibited_fields_are_rejected_before_work() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().to_str().unwrap();
        for field in [
            "dangerouslyDisableSandbox",
            "command",
            "args",
            "shell",
            "conda",
            "unexpected",
        ] {
            let mut input = json!({"code": "console.log(1)"});
            input[field] = json!("value");
            let error = execute(input, cwd).await.unwrap_err().to_string();
            assert!(error.contains(field), "{field}: {error}");
        }
        for input in [
            json!({}),
            json!({"code": 1}),
            json!({"code": "   "}),
            json!({"code": "x", "run_in_background": "yes"}),
            json!({"code": "x", "env": []}),
        ] {
            assert!(execute(input, cwd).await.is_err());
        }
    }

    #[test]
    fn sandbox_policy_wraps_the_node_executable_without_a_shell() {
        let workspace = tempfile::tempdir().unwrap();
        let interpreter = ResolvedInterpreter {
            program: PathBuf::from("/usr/bin/node"),
            source: "parameter",
        };
        let policy = json!({
            "writable": [workspace.path().to_string_lossy()],
            "network": false,
            "network_rules": null,
            "allow_unsandboxed": true
        });
        let wrapped = build_command(
            Some(&policy),
            &interpreter,
            Path::new("/tmp/snippet.cjs"),
            workspace.path(),
            workspace.path(),
            &[],
        );
        #[cfg(unix)]
        {
            let command = wrapped.unwrap().0;
            let program = command.as_std().get_program().to_string_lossy();
            assert!(
                program.ends_with("bwrap") || program == "/usr/bin/sandbox-exec",
                "{program}"
            );
        }
        #[cfg(windows)]
        assert!(
            wrapped.is_err(),
            "Windows must refuse the sandbox explicitly"
        );
    }

    #[test]
    fn sandbox_host_write_check_refuses_a_read_only_temp() {
        let workspace = tempfile::tempdir().unwrap();
        let plan = plan_saved_target(workspace.path(), Path::new("x.cjs")).unwrap();
        let allowed = json!({
            "writable": [workspace.path().to_string_lossy()],
            "protected": []
        });
        assert!(ensure_save_allowed(Some(&allowed), &plan).is_ok());
        for settings in [
            json!({"mode":"read-only"}),
            json!({"mode":"workspace-write","filesystem":{"protect":["temp/x.cjs"]}}),
        ] {
            let policy =
                sandbox::policy(&settings, workspace.path(), workspace.path(), &[]).unwrap();
            assert!(ensure_save_allowed(Some(&policy), &plan).is_err());
            assert!(!workspace.path().join("temp").exists());
        }
        let denied = json!({"writable": [], "protected": []});
        let error = ensure_save_allowed(Some(&denied), &plan)
            .unwrap_err()
            .to_string();
        assert!(error.contains("read-only"), "{error}");
        assert!(ensure_save_allowed(None, &plan).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn sandbox_env_is_applied_inside_the_wrapper() {
        let workspace = tempfile::tempdir().unwrap();
        let interpreter = ResolvedInterpreter {
            program: PathBuf::from("/usr/bin/node"),
            source: "parameter",
        };
        let policy = json!({
            "writable": [workspace.path().to_string_lossy()],
            "network": false,
            "network_rules": null,
            "allow_unsandboxed": true
        });
        let env = vec![("DCL_CHILD".to_owned(), "visible".to_owned())];
        let (command, _) = build_command(
            Some(&policy),
            &interpreter,
            Path::new("/tmp/snippet.cjs"),
            workspace.path(),
            workspace.path(),
            &env,
        )
        .unwrap();
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        let env_position = args
            .iter()
            .position(|argument| argument == "/usr/bin/env")
            .expect("the sandbox runs env inside the boundary");
        let assignment = args
            .iter()
            .position(|argument| argument == "DCL_CHILD=visible")
            .expect("the requested value is passed to env");
        assert!(assignment > env_position, "{args:?}");
        assert!(args.iter().any(|argument| argument == "/usr/bin/node"));
        assert!(
            command
                .as_std()
                .get_envs()
                .all(|(name, _)| name.to_string_lossy() != "DCL_CHILD"),
            "the wrapper must not start with user environment values"
        );
    }

    #[test]
    fn competing_saved_writes_are_busy_and_the_target_is_unchanged() {
        let directory = tempfile::tempdir().unwrap();
        let plan = plan_saved_target(directory.path(), Path::new("saved.cjs")).unwrap();
        let target = plan.root.join(&plan.relative);
        let lock = SavedLock::acquire(&plan).unwrap();
        std::fs::write(&target, "old").unwrap();
        match SavedLock::acquire(&plan) {
            Ok(_) => panic!("a second writer must not acquire the lock"),
            Err(error) => assert!(error.to_string().contains("busy"), "{error}"),
        }
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        drop(lock);
        let lock = SavedLock::acquire(&plan).unwrap();
        drop(lock);
        assert!(!plan.root.join(".saved.cjs.dcl-node.lock").exists());
    }

    #[tokio::test]
    async fn explicit_invalid_interpreter_fails_even_when_the_default_exists() {
        let workspace = tempfile::tempdir().unwrap();
        let error = execute(
            json!({"code": "console.log(1)", "interpreter": "/definitely/missing/node"}),
            workspace.path().to_str().unwrap(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("/definitely/missing/node"), "{error}");
    }

    #[tokio::test]
    async fn a_temporary_snippet_requires_relative_to_the_working_directory() {
        if !node_available() {
            eprintln!("skipping Node execution check: no node executable found");
            return;
        }
        let workspace = tempfile::tempdir().unwrap();
        let sub = workspace.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("data.json"), r#"{"n":1}"#).unwrap();
        // A module of the project still resolves from its own directory.
        std::fs::write(
            sub.join("lib.cjs"),
            "module.exports = require('./data.json').n + 1;",
        )
        .unwrap();
        let run = |code: &str| {
            let input = json!({ "code": code });
            let cwd = workspace.path().to_str().unwrap().to_owned();
            async move { execute(input, &cwd).await.unwrap() }
        };
        let output = run("'use strict'; console.log(require('./sub/data.json').n, require('./sub/lib.cjs'), require.main === module, process.execArgv.length)").await;
        let stdout = output["stdout"].as_str().unwrap();
        assert!(stdout.starts_with("1 2 true 0"), "{output}");
        let output = run("require('./missing.json')").await;
        assert_eq!(output["success"], false);
        let error = output["stderr"].as_str().unwrap();
        assert!(error.contains("missing.json"), "{error}");
    }

    #[tokio::test]
    async fn ephemeral_snippets_are_commonjs_files_with_eof_stdin() {
        if !node_available() {
            eprintln!("skipping Node execution check: no node executable found");
            return;
        }
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(
            workspace.path().join("package.json"),
            r#"{"type":"module"}"#,
        )
        .unwrap();
        let cwd = workspace.path().to_str().unwrap();
        let output = execute(
            json!({
                "code": "const fs = require('fs'); console.log(__filename); console.log(__dirname); console.log(typeof require); console.log(typeof module); console.log(fs.readFileSync(0).length); console.log(process.cwd()); for (const p of [__dirname, __filename]) console.log((fs.statSync(p).mode & 0o777).toString(8));"
            }),
            cwd,
        )
        .await
        .unwrap();
        let stdout = output["stdout"].as_str().unwrap();
        let mut lines = stdout.lines();
        let file = PathBuf::from(lines.next().unwrap());
        let directory = PathBuf::from(lines.next().unwrap());
        assert_eq!(file.file_name().unwrap().to_string_lossy(), ENTRY_FILE);
        assert_eq!(file.parent().unwrap(), directory);
        assert!(directory
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(TEMP_PREFIX));
        assert_eq!(lines.next(), Some("function"));
        assert_eq!(lines.next(), Some("object"));
        assert_eq!(lines.next(), Some("0"));
        assert_eq!(
            PathBuf::from(lines.next().unwrap()).canonicalize().unwrap(),
            workspace.path().canonicalize().unwrap()
        );
        #[cfg(unix)]
        {
            assert_eq!(lines.next(), Some("700"));
            assert_eq!(lines.next(), Some("600"));
        }
        assert!(
            !directory.exists(),
            "the temporary directory must be removed"
        );
        assert_eq!(output["script_saved"], false);
        assert!(output.get("script_path").is_none());
    }

    #[tokio::test]
    async fn real_node_reports_streams_exit_codes_and_bounded_output() {
        if !node_available() {
            eprintln!("skipping Node execution check: no node executable found");
            return;
        }
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().to_str().unwrap();
        let output = execute(
            json!({"code": "console.log('out'); console.error('err')"}),
            cwd,
        )
        .await
        .unwrap();
        assert_eq!(output["stdout"], "out\n", "{output}");
        assert_eq!(output["stderr"], "err\n", "{output}");
        assert_eq!(output["exit_code"], 0, "{output}");
        assert_eq!(output["success"], true, "{output}");
        assert_eq!(output["shell"], "node", "{output}");
        assert_eq!(output["interpreter_source"], "PATH", "{output}");
        assert!(output["interpreter"]
            .as_str()
            .is_some_and(|path| Path::new(path).is_absolute()));

        let output = execute(json!({"code": "process.exit(7)"}), cwd)
            .await
            .unwrap();
        assert_eq!(output["exit_code"], 7, "{output}");
        assert_eq!(output["success"], false, "{output}");
        let output = execute(json!({"code": "process.exit(141)"}), cwd)
            .await
            .unwrap();
        assert_eq!(output["exit_code"], 141, "{output}");
        assert_eq!(output["success"], false, "{output}");

        let missing = json!({"code": "require('@playwright/test')"});
        let output = execute(missing, cwd).await.unwrap();
        assert!(
            output["hint"].as_str().unwrap().contains("playwright-core"),
            "{output}"
        );

        let output = execute(json!({"code": "const value = 1;"}), cwd)
            .await
            .unwrap();
        assert_eq!(output["stdout"], "", "{output}");
        assert_eq!(output["success"], true, "{output}");

        let output = execute(json!({"code": "console.log('x'.repeat(1200000))"}), cwd)
            .await
            .unwrap();
        assert_eq!(output["stdout_truncated"], true, "{output}");
        assert!(
            output["stdout"].as_str().unwrap().len() < 1_200_000,
            "stdout should be bounded"
        );

        let output = execute_blocking(json!({"code": "console.log('sync')"}), cwd).unwrap();
        assert_eq!(output["stdout"], "sync\n");
    }

    #[tokio::test]
    async fn cwd_outside_the_workspace_is_rejected_before_execution() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let error = execute(
            json!({
                "code": "console.log(1)",
                "cwd": outside.path().to_str().unwrap()
            }),
            workspace.path().to_str().unwrap(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("outside the allowed paths"), "{error}");
    }
}
