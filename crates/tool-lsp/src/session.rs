use super::*;
pub async fn execute(input: Value, cwd: &str) -> Result<Value> {
    execute_in(runtime(), input, cwd).await
}
pub(super) async fn execute_in(
    runtime: &Arc<Runtime>,
    mut input: Value,
    cwd: &str,
) -> Result<Value> {
    let position_base = input
        .get("position_base")
        .and_then(Value::as_u64)
        .unwrap_or(if input.get("filePath").is_some() {
            1
        } else {
            0
        });
    if position_base > 1 {
        bail!("position_base must be 0 or 1");
    }
    if input.get("path").is_none() {
        input["path"] = input["filePath"].clone();
    }
    apply_configuration(runtime, &mut input, cwd)?;
    lifecycle_options(&input)?;
    if input.get("operation").is_none() {
        let action = input["action"]
            .as_str()
            .context("operation or legacy action is required")?;
        input["operation"] = json!(if action == "symbols" {
            "document_symbols"
        } else {
            action
        });
    }
    if input.get("server").is_none() || input.get("language_id").is_none() {
        let extension = std::path::Path::new(input["path"].as_str().unwrap_or(""))
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let (language, language_id) = crate::servers::for_extension(extension)
            .with_context(|| format!("No default language server for .{extension} files; specify server and language_id"))?;
        if input.get("server").is_none() {
            let workspace = std::path::Path::new(cwd);
            let launch = crate::servers::locate(language, workspace)
                .with_context(|| crate::servers::missing_message(language))?;
            input["server"] = json!(launch.command.to_string_lossy());
            if input.get("args").is_none() {
                input["args"] = json!(launch.args);
            }
            if input.get("initialization_options").is_none() {
                if let Some(options) = crate::servers::initialization_options(language) {
                    input["initialization_options"] = options;
                }
            }
        }
        if input.get("language_id").is_none() {
            input["language_id"] = json!(language_id);
        }
    }
    let note = if input["language_id"] == "python" {
        select_python_environment(&mut input, cwd)?
    } else {
        None
    };
    for field in ["line", "character"] {
        let value = input
            .get(field)
            .map(|value| {
                value
                    .as_u64()
                    .context("Positions must be nonnegative integers")
            })
            .transpose()?
            .unwrap_or(position_base);
        input[field] = json!(value
            .checked_sub(position_base)
            .context("One-based positions must be at least 1")?);
    }
    let seconds = request_timeout_secs(&input)?;
    let start = tokio::time::Instant::now();
    // Reserve the last quarter for repeating an incomplete query after indexing.
    let settle_by = start + Duration::from_millis(seconds * 750);
    let mut result = tokio::time::timeout_at(
        start + Duration::from_secs(seconds),
        session(runtime, input, cwd, settle_by),
    )
    .await
    .with_context(|| {
        format!("Language server request timed out after {seconds}s (total timeout_secs deadline)")
    })??;
    if let Some(note) = note {
        result["note"] = json!(note);
    }
    Ok(result)
}

fn searches_workspace(input: &Value) -> bool {
    matches!(
        input["operation"].as_str(),
        Some(
            "findReferences"
                | "references"
                | "goToImplementation"
                | "incomingCalls"
                | "workspaceSymbol"
        )
    )
}

/// What to start the server with. The pool key keeps the original options, so
/// later queries of any kind reuse this server. Explicit options are kept.
pub(super) fn startup_options(input: &Value, low_memory: bool) -> Value {
    let options = input
        .get("initialization_options")
        .cloned()
        .unwrap_or(json!({}));
    let defaults = || servers::by_id("rust").and_then(servers::initialization_options);
    if !low_memory
        && is_rust_analyzer(input)
        && searches_workspace(input)
        && defaults().as_ref() == Some(&options)
    {
        return servers::primed(options);
    }
    options
}

pub(super) fn request_timeout_secs(input: &Value) -> Result<u64> {
    if let Some(value) = input.get("timeout_secs") {
        return value
            .as_u64()
            .filter(|seconds| (1..=120).contains(seconds))
            .context("LSP timeout_secs must be an integer from 1 to 120");
    }
    // With eager cache priming disabled, rust-analyzer can spend more than
    // 30s resolving workspace-wide uses *after* it reports quiescence.
    if is_rust_analyzer(input) && searches_workspace(input) {
        Ok(90)
    } else {
        Ok(30)
    }
}

/// Point the server at the project's virtual environment. Without it a server
/// installed elsewhere cannot see the project's packages. Returns a note when
/// several environments fit.
pub(super) fn select_python_environment(input: &mut Value, cwd: &str) -> Result<Option<String>> {
    use crate::servers::{is_python_environment, python_environments};
    const VARIABLE: &str = "VIRTUAL_ENV";
    let chosen = if let Some(path) = input.get("pythonEnv").and_then(Value::as_str) {
        let path = std::path::PathBuf::from(resolve_path(path, cwd)?);
        if !is_python_environment(&path) {
            bail!(
                "pythonEnv is not a virtual environment (no pyvenv.cfg): {}",
                path.display()
            );
        }
        path
    } else {
        let active = std::env::var_os(VARIABLE)
            .is_some_and(|path| is_python_environment(std::path::Path::new(&path)));
        if active || input["env"][VARIABLE].is_string() {
            return Ok(None);
        }
        let file = resolve_path(input["path"].as_str().unwrap_or_default(), cwd)?;
        // A missing file is reported by the request itself.
        let (Ok(file), Ok(root)) = (
            std::path::Path::new(&file).canonicalize(),
            std::path::Path::new(cwd).canonicalize(),
        ) else {
            return Ok(None);
        };
        let mut found = python_environments(&file, &root);
        if found.len() > 1 {
            let paths: Vec<_> = found
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            return Ok(Some(format!(
                "Several virtual environments fit this file, so installed packages were not resolved. Pass one as pythonEnv: {}",
                paths.join(", ")
            )));
        }
        let Some(path) = found.pop() else {
            return Ok(None);
        };
        path
    };
    if !input["env"].is_object() {
        input["env"] = json!({});
    }
    input["env"][VARIABLE] = json!(chosen.to_string_lossy());
    Ok(None)
}

/// Status of the servers this project needs, shown when the tool is loaded.
pub fn project_summary(cwd: &str) -> Option<String> {
    let configured = configured(cwd).unwrap_or_default();
    crate::servers::project_summary(std::path::Path::new(cwd), &configured)
}

// A Rust file opened outside the session is otherwise just a syntax tree, even
// after rust-analyzer finishes indexing. Only change the advertised workspace,
// not command resolution, process cwd, or ownership of the pooled server.
pub(super) fn analysis_root<'a>(
    input: &Value,
    root: &'a std::path::Path,
    file: &'a std::path::Path,
) -> &'a std::path::Path {
    if file.starts_with(root) || input.get("workspace_folder").is_some() || !is_rust_analyzer(input)
    {
        return root;
    }
    file.ancestors()
        .skip(1)
        .find(|dir| dir.join("Cargo.toml").is_file() || dir.join("rust-project.json").is_file())
        .unwrap_or(root)
}

async fn session(
    runtime: &Arc<Runtime>,
    input: Value,
    cwd: &str,
    settle_by: tokio::time::Instant,
) -> Result<Value> {
    let executable = input["server"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("server is required")?;
    let path = std::path::PathBuf::from(resolve_path(
        input["path"].as_str().context("path is required")?,
        cwd,
    )?)
    .canonicalize()?;
    let uri =
        reqwest::Url::from_file_path(&path).map_err(|_| anyhow::anyhow!("Invalid document URI"))?;
    let root = std::path::Path::new(cwd).canonicalize()?;
    let workspace = analysis_root(&input, &root, &path);
    let method = match input["operation"]
        .as_str()
        .context("operation is required")?
    {
        "hover" => "textDocument/hover",
        "definition" | "goToDefinition" => "textDocument/definition",
        "references" | "findReferences" => "textDocument/references",
        "document_symbols" | "documentSymbol" => "textDocument/documentSymbol",
        "workspaceSymbol" => "workspace/symbol",
        "goToImplementation" => "textDocument/implementation",
        "prepareCallHierarchy" | "incomingCalls" | "outgoingCalls" => {
            "textDocument/prepareCallHierarchy"
        }
        "diagnostics" => "textDocument/diagnostic",
        _ => bail!("Unknown LSP operation"),
    };
    let key = serde_json::to_string(
        &json!({"root":root,"analysis_root":workspace,"server":executable,"args":input["args"],"env":input["env"],"settings":input["settings"],"initialization_options":input["initialization_options"],"workspace_folder":input["workspace_folder"],"startupTimeout":input["startupTimeout"],"maxRestarts":input["maxRestarts"],"generation":input["_lsp_generation"]}),
    )?;
    let recovery = runtime
        .recovery
        .lock()
        .map_err(|_| anyhow::anyhow!("LSP recovery lock poisoned"))?
        .entry(key.clone())
        .or_default()
        .clone();
    let mut failures = recovery.lock().await;
    let _slot = runtime.limits.slots.acquire().await?;
    let mut text = read_document(&path).await?;
    if !current_generation(runtime, &key) {
        bail!("LSP configuration changed before this request started; retry the request");
    }
    let cached = {
        let mut pool = runtime.pool.lock().await;
        pool.retain(|key, (time, _)| {
            current_generation(runtime, key) && time.elapsed() < runtime.limits.idle
        });
        let cached = pool.remove(&key).map(|(_, server)| server);
        // Reserve capacity for active requests before spawning, not merely
        // when they return to the idle pool.
        let remaining = if runtime.limits.low_memory() {
            0
        } else {
            runtime.limits.slots.available_permits()
        };
        while pool.len() > remaining {
            if let Some(oldest) = pool
                .iter()
                .min_by_key(|(_, (time, _))| *time)
                .map(|(k, _)| k.clone())
            {
                pool.remove(&oldest);
            }
        }
        cached
    };
    let (_, max_restarts) = lifecycle_options(&input)?;
    let mut server = match cached {
        Some(mut server) => {
            if server.child.try_wait()?.is_none() {
                server
            } else {
                *failures = failures.saturating_add(1);
                start_with_recovery(&input, &root, workspace, &mut failures, max_restarts).await?
            }
        }
        _ => start_with_recovery(&input, &root, workspace, &mut failures, max_restarts).await?,
    };
    let activity = Arc::new(Activity {
        root,
        command: executable.to_owned(),
        pid: server.child.id().context("Missing server PID")?,
        indexing: server.state.observed_indexing.clone(),
    });
    {
        let mut busy = runtime
            .active
            .lock()
            .map_err(|_| anyhow::anyhow!("LSP activity lock poisoned"))?;
        busy.retain(|item| item.strong_count() != 0);
        busy.push(Arc::downgrade(&activity));
    }
    let mut retry = false;
    // Symbols of one file come from its syntax and need no index.
    let mut waited = method == "textDocument/documentSymbol";
    let result = loop {
        let was_busy = server.state.busy;
        let result = query(&mut server, &input, method, &uri, &text, retry).await;
        // An answer given while the server still indexes misses results. Ask
        // again once it is done, or keep this one when time runs short.
        if !waited && result.is_ok() && (was_busy || server.state.indexing()) {
            waited = true;
            if settled(&mut server, settle_by).await? {
                continue;
            }
        }
        if !retry
            && result
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<ProtocolError>())
                .is_some_and(|e| e.code == -32801)
        {
            // ContentModified: reread and force a new document version even
            // when the bytes are unchanged, within the original deadline.
            retry = true;
            text = read_document(&path).await?;
            continue;
        }
        break result;
    };
    let result = result.map(|mut value| {
        let raw = input["raw"].as_bool().unwrap_or(input.get("filePath").is_none() || input.get("action").is_some());
        if !raw { output::compact(&mut value); }
        let indexing = server.state.indexing();
        json!({"path":path,"operation":input["operation"],"result":value,"position_base":if raw {0} else {1},"position_encoding":"utf-16","indexing":indexing,"complete":!indexing})
    });
    drop(activity);
    let reusable = result
        .as_ref()
        .err()
        .is_none_or(|err| err.is::<ProtocolError>());
    if reusable && input.get("reuse").and_then(Value::as_bool).unwrap_or(true) {
        recycle(runtime.clone(), key, server).await;
    } else {
        if result
            .as_ref()
            .err()
            .is_some_and(|error| error.is::<Disconnected>() || error.is::<std::io::Error>())
            || (result.is_err() && server.child.try_wait()?.is_some())
        {
            *failures = failures.saturating_add(1);
            if let Some(detail) = server.stderr.detail().await {
                return result.map_err(|err| {
                    err.context(format!("Language server disconnected; stderr: {detail}"))
                });
            }
        }
        server.shutdown().await;
    }
    result
}

async fn read_document(path: &std::path::Path) -> Result<String> {
    use tokio::io::AsyncReadExt;
    const MAX: u64 = 8 * 1024 * 1024;
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await?
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > MAX as usize {
        bail!("LSP document exceeds 8 MiB");
    }
    String::from_utf8(bytes).context("LSP document must be UTF-8")
}

/// Wait for indexing to end; false if `deadline` came first.
async fn settled(server: &mut Server, deadline: tokio::time::Instant) -> Result<bool> {
    let Server {
        writer,
        reader,
        state,
        ..
    } = server;
    while state.indexing() {
        let next = receive_buffered(reader, &mut state.pending_frame);
        match tokio::time::timeout_at(deadline, next).await {
            Ok(message) => state.handle(writer, &message?).await?,
            Err(_) => return Ok(false),
        }
    }
    Ok(true)
}

async fn query(
    server: &mut Server,
    input: &Value,
    method: &str,
    uri: &reqwest::Url,
    text: &str,
    retry: bool,
) -> Result<Value> {
    let Server {
        writer,
        reader,
        state,
        capabilities,
        documents,
        ..
    } = server;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hash);
    let hash = hash.finish();
    match documents.get(uri.as_str()).copied() {
        Some((previous, version)) if retry || previous != hash => {
            state.diagnostics.remove(uri.as_str());
            state.document_versions.insert(uri.to_string(), version + 1);
            send(writer,&json!({"jsonrpc":"2.0","method":"textDocument/didChange","params":{"textDocument":{"uri":uri.as_str(),"version":version+1},"contentChanges":[{"text":text}]}})).await?;
            documents.insert(uri.to_string(), (hash, version + 1));
        }
        None => {
            if documents.len() >= 64 {
                if let Some(old) = documents.keys().next().cloned() {
                    send(writer,&json!({"jsonrpc":"2.0","method":"textDocument/didClose","params":{"textDocument":{"uri":old}}})).await?;
                    documents.remove(&old);
                    state.diagnostics.remove(&old);
                    state.reported_diagnostics.remove(&old);
                    state.document_versions.remove(&old);
                }
            }
            state.document_versions.insert(uri.to_string(), 1);
            send(writer,&json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":uri.as_str(),"languageId":input["language_id"].as_str().context("language_id is required")?,"version":1,"text":text}}})).await?;
            documents.insert(uri.to_string(), (hash, 1));
        }
        _ => {}
    }
    let mut params = json!({"textDocument":{"uri":uri.as_str()}});
    if !matches!(
        method,
        "textDocument/documentSymbol" | "textDocument/diagnostic" | "workspace/symbol"
    ) {
        params["position"] = json!({"line":input["line"],"character":input["character"]});
    }
    if method == "textDocument/references" {
        params["context"] = json!({"includeDeclaration":input.get("include_declaration").and_then(Value::as_bool).unwrap_or(true)});
    }
    if method == "workspace/symbol" {
        params = json!({"query":input.get("query").and_then(Value::as_str).unwrap_or("")});
    }
    let mut value;
    if method == "textDocument/diagnostic"
        && !capabilities
            .get("diagnosticProvider")
            .is_some_and(|value| value.is_object() || value == &Value::Bool(true))
    {
        // Older servers publish diagnostics asynchronously rather than implement pull diagnostics.
        loop {
            if let Some(items) = state.diagnostics.get(uri.as_str()).cloned() {
                value = json!({"kind":"full","items":items});
                break;
            }
            let message = receive_buffered(reader, &mut state.pending_frame).await?;
            state.handle(writer, &message).await?;
        }
    } else {
        let id = if retry { 3 } else { 2 };
        send(
            writer,
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
        .await?;
        value = response(reader, writer, id, state).await?;
    }
    if matches!(
        input["operation"].as_str(),
        Some("incomingCalls" | "outgoingCalls")
    ) {
        let mut calls = Vec::new();
        let items = value.as_array().cloned().unwrap_or_default();
        let calls_method = if input["operation"] == "incomingCalls" {
            "callHierarchy/incomingCalls"
        } else {
            "callHierarchy/outgoingCalls"
        };
        for (index, item) in items.into_iter().enumerate() {
            let id = 10 + index as u64;
            send(
                writer,
                &json!({"jsonrpc":"2.0","id":id,"method":calls_method,"params":{"item":item}}),
            )
            .await?;
            let result = response(reader, writer, id, state).await?;
            if let Some(results) = result.as_array() {
                calls.extend(results.iter().cloned());
            }
        }
        value = Value::Array(calls);
    }
    Ok(value)
}

async fn start_with_recovery(
    input: &Value,
    root: &std::path::Path,
    workspace: &std::path::Path,
    failures: &mut u64,
    max_restarts: u64,
) -> Result<Server> {
    if *failures > max_restarts {
        bail!("Language server exceeded maxRestarts ({max_restarts}) after {failures} consecutive failed starts/crashes; change its configuration or restart the application before retrying");
    }
    match start_server(input, root, workspace).await {
        Ok(server) => {
            *failures = 0;
            Ok(server)
        }
        Err(error) => {
            *failures = failures.saturating_add(1);
            Err(error)
        }
    }
}

async fn start_server(
    input: &Value,
    root: &std::path::Path,
    workspace: &std::path::Path,
) -> Result<Server> {
    let workspace_override = input
        .get("workspace_folder")
        .map(|value| -> Result<std::path::PathBuf> {
            let path = std::path::Path::new(
                value
                    .as_str()
                    .context("LSP workspaceFolder must be a string")?,
            );
            Ok(if path.is_absolute() {
                path.to_path_buf()
            } else {
                root.join(path)
            }
            .canonicalize()?)
        })
        .transpose()?;
    let workspace = workspace_override.as_deref().unwrap_or(workspace);
    let root_uri = reqwest::Url::from_directory_path(workspace)
        .map_err(|_| anyhow::anyhow!("Invalid LSP workspaceFolder URI"))?;
    let root = workspace_override.as_deref().unwrap_or(root);
    let requested = input["server"].as_str().context("server is required")?;
    // A known server missing from PATH may still be a managed install.
    let resolved = crate::servers::resolve_command(requested, root);
    let executable = resolved
        .as_ref()
        .map_or(std::path::Path::new(requested), |launch| {
            launch.command.as_path()
        });
    let mut command = tokio::process::Command::new(executable);
    if let Some(launch) = &resolved {
        command.args(&launch.args);
    }
    if let Some(env) = input.get("env") {
        for (key, value) in env.as_object().context("env must be an object")? {
            command.env(key, value.as_str().context("env values must be strings")?);
        }
    }
    if let Some(args) = input.get("args") {
        for arg in args.as_array().context("args must be an array")? {
            command.arg(arg.as_str().context("args must contain strings")?);
        }
    }
    command
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let known = crate::servers::LANGUAGES
                .iter()
                .find(|language| language.command == requested);
            bail!(
                "{}",
                known.map(crate::servers::missing_message).unwrap_or_else(|| format!(
                    "Cannot start language server '{requested}': it was not found. Install it, or configure the full path to its executable"
                ))
            );
        }
        Err(error) => return Err(anyhow::Error::new(error).context("Cannot start language server")),
    };
    let process_tree = crate::process::ProcessTree::new(
        child.id().context("Missing language server process ID")?,
    )?;
    let mut writer = child.stdin.take().context("Missing server stdin")?;
    let mut stderr = stderr::Stderr::drain(child.stderr.take().context("Missing server stderr")?);
    let mut reader = BufReader::new(child.stdout.take().context("Missing server stdout")?);
    let mut state = ClientState {
        settings: input.get("settings").cloned().unwrap_or(json!({})),
        workspace_folders: json!([{"uri":root_uri.as_str(),"name":workspace.file_name().and_then(|n|n.to_str()).unwrap_or("workspace")}]),
        ..Default::default()
    };
    let initialize = async {
        send(&mut writer,&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"processId":std::process::id(),"rootUri":root_uri.as_str(),"clientInfo":{"name":"deepseek-code"},"initializationOptions":startup_options(input, runtime().limits.low_memory()),"capabilities":{"window":{"workDoneProgress":true},"experimental":{"serverStatusNotification":true},"general":{"positionEncodings":["utf-16"]},"textDocument":{"diagnostic":{},"documentSymbol":{"hierarchicalDocumentSymbolSupport":true},"hover":{"contentFormat":["markdown","plaintext"]},"callHierarchy":{}},"workspace":{"applyEdit":false,"configuration":true,"workspaceFolders":true}},"workspaceFolders":state.workspace_folders}})).await?;
        let initialized = response(&mut reader, &mut writer, 1, &mut state).await?;
        // A semantic response can precede the first serverStatus notification.
        if initialized["serverInfo"]["name"] == "rust-analyzer" {
            state.busy = true;
            state.observed_indexing.store(true, Ordering::Relaxed);
        }
        if let Some(encoding) = initialized["capabilities"]["positionEncoding"].as_str() {
            if encoding != "utf-16" {
                bail!("Language server selected unsupported position encoding: {encoding}");
            }
        }
        send(
            &mut writer,
            &json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
        )
        .await?;
        Ok::<_, anyhow::Error>(initialized)
    };
    let initialized = if let Some(timeout) = lifecycle_options(input)?.0 {
        tokio::time::timeout(timeout, initialize)
            .await
            .with_context(|| {
                format!(
                    "Language server initialization timed out after {}ms (startupTimeout)",
                    timeout.as_millis()
                )
            })?
    } else {
        initialize.await
    };
    let initialized = match initialized {
        Ok(value) => value,
        Err(err) => {
            if let Some(detail) = stderr.detail().await {
                if matches!(detail, stderr::Diagnostic::MissingRustAnalyzer(_)) {
                    bail!("{detail}\nIf permitted, run the fix in the same workspace. After installation succeeds, retry the original LSP call once with the same arguments.");
                }
                let context = format!("{err}; stderr: {detail}");
                return Err(err.context(context));
            }
            return Err(err);
        }
    };
    send(&mut writer,&json!({"jsonrpc":"2.0","method":"workspace/didChangeConfiguration","params":{"settings":state.settings}})).await?;

    Ok(Server {
        child,
        stderr,
        _process_tree: process_tree,
        writer,
        reader,
        state,
        capabilities: initialized["capabilities"].clone(),
        documents: HashMap::new(),
    })
}
