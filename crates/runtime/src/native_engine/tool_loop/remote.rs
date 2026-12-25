//! Tool calls of a remote project: the local side that sends a call to the
//! host, and the host's side that runs it with the ordinary tool code.
use super::*;
use crate::remote_project::{place, protocol::Work, takes_host, unavailable, Place, LOCAL, REMOTE};

/// What the client says of a call that certainly did not run.
const NOT_STARTED: &[&str] = &["Cannot use the remote host", "did not start on the remote host"];

/// The files or searches of a call, or the call itself.
fn parts<'a>(name: &str, input: &'a Value) -> Vec<&'a Value> {
    let key = if name == "Read" { "files" } else { "searches" };
    match input[key].as_array().filter(|_| matches!(name, "Read" | "Grep" | "Glob")) {
        Some(entries) => entries.iter().collect(),
        None => vec![input],
    }
}

/// The input as the tool itself knows it.
pub(super) fn without_host(input: &Value) -> Value {
    let mut input = input.clone();
    let Some(fields) = input.as_object_mut() else {
        return input;
    };
    fields.remove("host");
    for key in ["files", "searches"] {
        for entry in fields.get_mut(key).and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(entry) = entry.as_object_mut() {
                entry.remove("host");
            }
        }
    }
    input
}

impl ToolLoopExecutor {
    /// The folder tools work in: on the host for a remote project.
    pub(super) fn tool_root(&self) -> &str {
        self.remote.as_ref().map_or(&self.workspace_cwd, |project| &project.root)
    }

    pub(super) fn place_refusal(&self, name: &str) -> Option<String> {
        let custom = || self.customization().is_ok_and(|saved| saved.custom_tool(name).is_some());
        if let Some(reason) = crate::subprocess::refusal(name, custom) {
            return Some(reason);
        }
        self.remote.as_ref()?;
        (place(name) == Place::Unavailable || custom()).then(|| unavailable(name))
    }

    /// The host that runs this call. The engine's own files, such as a saved
    /// tool result or a memory, stay on this computer.
    pub(super) fn remote_for(
        &self,
        name: &str,
        input: &Value,
    ) -> Option<&crate::remote_project::Project> {
        let project = self.remote.as_ref()?;
        if name == "Browser" {
            return (input["host"] == REMOTE).then_some(project);
        }
        if place(name) != Place::Remote {
            return None;
        }
        let parts = parts(name, input);
        let chosen = takes_host(name)
            && (input.get("host").is_some() || parts.iter().any(|part| part.get("host").is_some()));
        if !chosen && self.memory_target(name, input).is_ok_and(|t| t.is_some()) {
            return None;
        }
        if matches!(name, "Read" | "Grep" | "Glob" | "ListDir")
            && !parts.is_empty()
            && parts.iter().all(|part| self.is_here(input, part))
        {
            return None;
        }
        Some(project)
    }

    /// Whether one file or search is on this computer: as `host` says, or
    /// without it, if the path is a file of the engine.
    fn is_here(&self, input: &Value, part: &Value) -> bool {
        match part.get("host").or_else(|| input.get("host")).and_then(Value::as_str) {
            Some(host) => host == LOCAL,
            None => part["file_path"]
                .as_str()
                .or_else(|| part["path"].as_str())
                .is_some_and(|path| self.own_file(path)),
        }
    }

    /// A file of the engine on this computer, not of the project.
    fn own_file(&self, path: &str) -> bool {
        let path = std::path::Path::new(path);
        let root = self.search_config_path.as_deref().and_then(crate::data_layout::data_root_of);
        root.is_some_and(|root| {
            path.starts_with(root)
                && !path.starts_with(root.join("remote"))
                && !path.starts_with(root.join("remote-agent"))
                && path.exists()
        })
    }

    /// Why a call cannot run where `host` says.
    pub(super) fn host_error(&self, name: &str, input: &Value) -> Option<&'static str> {
        self.remote.as_ref()?;
        if !takes_host(name) {
            return None;
        }
        let parts = parts(name, input);
        let mut hosts = parts.iter().copied().chain([input]).filter_map(|part| part.get("host"));
        if !hosts.all(|host| host == LOCAL || host == REMOTE) {
            return Some("host must be \"local\" or \"remote\"");
        }
        if name == "Browser" {
            return (input["host"] == REMOTE && crate::tools::browser::needs_this_computer(input))
                .then_some("Vault references, saveToVault and protected sign-in links work only in the Browser on the user's computer. No script sent.");
        }
        let local = |part: &&Value| part.get("host").or_else(|| input.get("host")).is_some_and(|host| host == LOCAL);
        let absolute = |part: &Value| {
            let path = part["file_path"].as_str().or_else(|| part["path"].as_str());
            path.is_some_and(|path| std::path::Path::new(path).is_absolute())
        };
        (!parts.into_iter().filter(local).all(absolute)).then_some(
            "host \"local\" needs an absolute path: the working directory is on the remote host",
        )
    }

    /// The working directory of a call that runs here. The folder of a remote
    /// project may exist on this computer too, but is not the workspace here.
    pub(super) fn local_cwd<'a>(&'a self, input: &Value, cwd: &'a str) -> &'a str {
        let entries = [&input["files"], &input["searches"]];
        let chosen = std::iter::once(input)
            .chain(entries.into_iter().filter_map(Value::as_array).flatten())
            .any(|part| part["host"] == LOCAL);
        if chosen { &self.workspace_cwd } else { cwd }
    }

    /// The calls a `Read`, `Grep` or `Glob` of both computers is made of, in
    /// order. Neighbouring files of one computer stay together; each search is
    /// a call of its own.
    pub(super) fn both_hosts(&self, name: &str, input: &Value) -> Option<Vec<Value>> {
        self.remote.as_ref()?;
        let (key, limit) = match name {
            "Read" => ("files", crate::tools::read::MAX_MULTI_FILES),
            "Grep" | "Glob" => ("searches", crate::tools::search::MAX_SEARCHES),
            _ => return None,
        };
        let entries = input[key].as_array()?;
        if entries.len() > limit || (key == "files" && input.get("select").is_some()) {
            return None;
        }
        let here = |entry: &Value| self.is_here(input, entry);
        if entries.iter().all(here) || !entries.iter().any(here) {
            return None;
        }
        let host = |entry: &Value| json!(if here(entry) { LOCAL } else { REMOTE });
        if key == "searches" {
            // Options outside the entries are refused by the ordinary search.
            if input.as_object()?.keys().any(|name| name != key && name != "host") {
                return None;
            }
            let with_host = |entry: &Value| {
                let mut entry = entry.clone();
                entry["host"] = host(&entry);
                entry
            };
            return entries.iter().all(Value::is_object).then(|| entries.iter().map(with_host).collect());
        }
        let parts = entries.chunk_by(|a, b| here(a) == here(b)).map(|files| {
            let mut part = input.clone();
            part["host"] = host(&files[0]);
            part[key] = files.iter().map(without_host).collect();
            part
        });
        Some(parts.collect())
    }

    /// Runs each part where its files are.
    pub(super) async fn run_on_both(
        &self,
        name: &str,
        input: &Value,
        parts: Vec<Value>,
        id: Option<&str>,
        cwd: &str,
        approved: bool,
    ) -> Result<Value> {
        use futures::StreamExt;
        let runs: Vec<_> = parts
            .iter()
            .map(|part| self.run_builtin_inner_with_id(name, part, id, cwd, approved))
            .collect();
        let results: Vec<_> = futures::stream::iter(runs).buffered(4).collect().await;
        if name == "Read" {
            return join_reads(input, results);
        }
        let root = self.search_config_path.as_deref().and_then(crate::data_layout::data_root_of);
        crate::tools::search::join(&parts, results, root)
    }

    /// Runs a script in the browser of the host. Its failures keep their kind,
    /// so an uncertain action is not repeated there either.
    async fn run_remote_browser(
        &self,
        project: &crate::remote_project::Project,
        mut input: Value,
        work: impl Fn(Value) -> Work,
    ) -> Result<Value> {
        use crate::tools::browser::{unpack_failure, TYPED_MESSAGE};
        if let Some(message) = self.last_typed_message() {
            input[TYPED_MESSAGE] = json!(message);
        } else if let Some(input) = input.as_object_mut() {
            input.remove(TYPED_MESSAGE);
        }
        self.recovery.remote_browser_allowed(&input)?;
        crate::remote_project::call(project, self.conv_id.as_deref(), work(input))
            .await
            .map_err(|error| {
                let text = error.to_string();
                if NOT_STARTED.iter().any(|part| text.contains(part)) {
                    return error;
                }
                let (error, checked) = unpack_failure(&text);
                let note = format!("Browser on the remote host `{}`; pass host:\"remote\" in every check of it.", project.target);
                match crate::tools::browser::classify_failure(&error) {
                    Some(crate::tools::browser::BrowserFailure::OutcomeUnknown) => {
                        let fault = if checked { recovery::Fault::OriginChecked } else { recovery::Fault::OutcomeUnknown };
                        error.context(note).context(fault)
                    }
                    _ => error,
                }
            })
    }

    pub(super) async fn run_remote(
        &self,
        project: &crate::remote_project::Project,
        name: &str,
        input: &Value,
        approved: bool,
    ) -> Result<Value> {
        let mut input = project.remote_input(input);
        if takes_host(name) {
            input = without_host(&input);
        }
        let mode = self
            .permission_manager
            .as_ref()
            .map(|manager| manager.get_mode())
            .unwrap_or_default();
        let work = |input: Value| Work::Tool {
            name: name.to_owned(),
            input,
            mode: crate::services::session_permission_mode::name(mode).to_owned(),
            approved,
            full_access: crate::permissions::full_access(),
        };
        let session = self.conv_id.clone();
        if name == "Browser" {
            return self.run_remote_browser(project, input, work).await;
        }
        if name != "Bash" || input["detach"] == true {
            let result = crate::remote_project::call(project, session.as_deref(), work(input)).await;
            return if takes_host(name) { name_host(result, &project.target) } else { result };
        }
        anyhow::ensure!(
            input["interaction"].is_null(),
            "interaction is not available for commands on a remote host yet"
        );
        // The task, its logs and its completion notice belong to this computer.
        // The host only runs the command, for as long as it is wanted.
        let shell = crate::tools::background_shell::RemoteShell::take(&mut input)?;
        let (project, work) = (project.clone(), work(input));
        let result = shell
            .run(move |logs| async move {
                crate::remote_project::call_shell(&project, session.as_deref(), work, logs).await
            })
            .await?;
        // Failure text is the same JSON a local command produces.
        if result["backgrounded"] != true && result["success"] == false {
            return Err(anyhow!(serde_json::to_string_pretty(&result)?));
        }
        Ok(result)
    }
}

/// Says which computer was searched when a path is missing there.
fn name_host(result: Result<Value>, target: &str) -> Result<Value> {
    static MISSING: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^(\[\d+\] patterns?=.*\nError: )?(Directory does not exist|Path does not exist|File not found): ").unwrap()
    });
    let note = format!("\n\nThis looked on the remote host `{target}`. For a path on the user's computer pass host:\"local\".");
    let missing = |value: &Value| {
        let failed = value["is_error"] == true
            || value["files"].as_array().is_some_and(|files| files.iter().any(|file| file["ok"] == false));
        value["content"].as_str().is_some_and(|text| {
            // Text of a found file can look like either message.
            MISSING.captures_iter(text).any(|found| failed || found.get(1).is_some())
        })
    };
    let add = |value: &mut Value| {
        let text = value["content"].as_str().unwrap_or_default();
        value["content"] = json!(format!("{text}{note}"));
    };
    match result {
        Ok(mut value) => {
            if missing(&value) {
                add(&mut value);
            }
            Ok(value)
        }
        Err(error) => {
            let text = error.to_string();
            match serde_json::from_str::<Value>(&text) {
                Ok(mut value) if missing(&value) => {
                    add(&mut value);
                    Err(anyhow!(serde_json::to_string_pretty(&value)?))
                }
                Err(_) if MISSING.is_match(&text) => Err(anyhow!("{text}{note}")),
                _ => Err(error),
            }
        }
    }
}

fn join_reads(input: &Value, results: Vec<Result<Value>>) -> Result<Value> {
    let (mut content, mut files) = (Vec::new(), Vec::new());
    for result in results {
        let value = match result {
            Ok(value) => value,
            // A part without any readable file reports its result as text.
            Err(error) => serde_json::from_str::<Value>(&error.to_string())
                .ok()
                .filter(|value| value["files"].is_array())
                .ok_or(error)?,
        };
        content.push(value["content"].as_str().unwrap_or_default().to_owned());
        files.extend(value["files"].as_array().into_iter().flatten().cloned());
    }
    let content = content.join("\n\n");
    let limit = crate::tools::read::MAX_TEXT_BYTES;
    let large = |value: &Value| value["allow_large"] == true;
    let all_large = input["files"].as_array().is_some_and(|files| files.iter().all(large));
    anyhow::ensure!(
        content.len() <= limit || large(input) || all_large,
        "Combined multi-file Read output ({} KB) exceeds the {} KB read limit. Read fewer files, use offset/limit, or pass allow_large=true.",
        content.len() / 1024,
        limit / 1024
    );
    let read = files.iter().filter(|file| file["ok"] == true).count();
    let mut result = json!({"content": content, "files": files, "is_error": read == 0});
    if read == 0 {
        return Err(anyhow!(serde_json::to_string_pretty(&result)?));
    }
    if read < files.len() {
        result["partial_success"] = json!(true);
    }
    Ok(result)
}

/// One conversation's tools on the host. It has no model, no hooks and no
/// permission prompt: all of these were handled before the call was sent.
pub(crate) struct RemoteSession {
    data: std::path::PathBuf,
    session: String,
    root: String,
    permissions: Arc<PermissionManager>,
    /// Runs calls side by side.
    runner: ToolLoopExecutor,
    /// Remembers which file versions the model has seen.
    files: Mutex<ToolLoopExecutor>,
}

impl RemoteSession {
    pub(crate) fn open(data: &std::path::Path, session: &str, root: String) -> Result<Self> {
        let session = uuid::Uuid::parse_str(session)
            .context("The session ID must be a UUID")?
            .to_string();
        let permissions = crate::runtime::default_permissions();
        let build = || {
            let (events, mut drained) = mpsc::channel::<EngineEvent>(1024);
            tokio::spawn(async move { while drained.recv().await.is_some() {} });
            ToolLoopExecutor::new(
                crate::native_engine::mcp_host::placeholder_provider(),
                Vec::new(),
                None,
                8192,
                events,
                root.clone(),
                ReasoningMode::Standard,
            )
            .with_conv_id(session.clone())
            .with_search_config_path(
                crate::data_layout::DataLayout::from_root(data).config_file("settings.json"),
            )
            .with_permission_manager(permissions.clone())
            .with_permission_host(false)
        };
        Ok(Self {
            data: data.to_path_buf(),
            runner: build(),
            files: Mutex::new(build()),
            session,
            root,
            permissions,
        })
    }

    pub(crate) async fn run(
        &self,
        id: &str,
        name: &str,
        input: &Value,
        mode: &str,
        approved: bool,
        relay: crate::tools::background_shell::Relay,
    ) -> Result<Value> {
        anyhow::ensure!(
            place(name) == Place::Remote || name == "Browser",
            "{name} does not run on a remote host"
        );
        self.permissions.set_mode(crate::services::session_permission_mode::parse(mode)?);
        if let Some(error) = self.files.lock().await.unread_file_error(name, input) {
            anyhow::bail!("{error}");
        }
        if name == "Browser" {
            use crate::tools::browser::{pack_failure, HOST_TYPED_MESSAGE, TYPED_MESSAGE};
            let mut input = input.clone();
            let typed = input.as_object_mut().and_then(|input| input.remove(TYPED_MESSAGE));
            let typed = typed.and_then(|id| id.as_str().map(str::to_owned));
            let run = self.runner.run_builtin(name, &input, id, &self.root, approved);
            return HOST_TYPED_MESSAGE.scope(typed, Box::pin(run)).await.map_err(|error| {
                let checked = matches!(
                    error.downcast_ref(),
                    Some(recovery::Fault::OriginChecked | recovery::Fault::PageClosed)
                );
                anyhow!(pack_failure(&error, checked))
            });
        }
        let run = self.runner.run_builtin(name, input, id, &self.root, approved);
        let run = crate::tools::background_shell::scope(
            Some((self.data.clone(), self.session.clone())),
            crate::tools::background_shell::relayed(relay, Box::pin(run)),
        );
        let value = run.await?;
        if matches!(
            name,
            "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "ApplyPatch"
        ) {
            let mut files = self.files.lock().await;
            let _ = files.finish_builtin(name, input, id, Ok(value.clone()));
            // Images are sent with the result; do not keep them.
            files.mcp_outputs.clear();
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(content: &str, ok: bool) -> Value {
        json!({"content":content,"files":[{"file_path":content,"ok":ok}],"is_error":!ok})
    }

    #[tokio::test]
    async fn a_call_runs_on_the_computer_of_its_paths_or_the_one_it_names() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let project = crate::remote_project::Project::open(&data, "box", "/srv/app").unwrap();
        let own = data.join("data/memory");
        std::fs::create_dir_all(&own).unwrap();
        let (events, _drained) = mpsc::channel::<EngineEvent>(8);
        let executor = |cwd: &std::path::Path| {
            ToolLoopExecutor::new(
                crate::native_engine::mcp_host::placeholder_provider(),
                Vec::new(),
                None,
                8192,
                events.clone(),
                cwd.to_string_lossy().into_owned(),
                ReasoningMode::Standard,
            )
            .with_search_config_path(crate::data_layout::DataLayout::from_root(&data).config_file("settings.json"))
        };
        // The record is found below the default data directory only.
        let mut remote = executor(&project.local);
        remote.remote = Some(project);
        let there = |name: &str, input: Value| remote.remote_for(name, &input).is_some();
        assert!(there("Glob", json!({"pattern":"*"})));
        assert!(!there("Glob", json!({"pattern":"*","path":own})));
        assert!(there("Glob", json!({"pattern":"*","path":own,"host":"remote"})));
        assert!(!there("Grep", json!({"searches":[{"pattern":"x","path":own}]})));
        assert!(!there("Read", json!({"file_path":"/etc/hosts","host":"local"})));
        assert!(!there("Browser", json!({"code":"1"})));
        assert!(there("Browser", json!({"code":"1","host":"remote"})));
        // Changing files and running commands stays on the host.
        assert!(there("Write", json!({"file_path":"/a","content":"","host":"local"})));
        assert!(there("Bash", json!({"command":"ls","host":"local"})));

        let mixed = json!({"searches":[{"pattern":"a"},{"pattern":"b","path":own},{"pattern":"c"}]});
        let split = remote.both_hosts("Glob", &mixed).unwrap();
        let hosts: Vec<_> = split.iter().map(|part| part["host"].as_str().unwrap()).collect();
        assert_eq!(hosts, ["remote", "local", "remote"]);
        assert!(remote.both_hosts("Glob", &json!({"searches":[{"pattern":"a"},{"pattern":"c"}]})).is_none());
        let files = json!({"files":[{"file_path":"a"},{"file_path":"b"},{"file_path":"/etc/hosts","host":"local"}]});
        let split = remote.both_hosts("Read", &files).unwrap();
        assert_eq!(split[0], json!({"host":"remote","files":[{"file_path":"a"},{"file_path":"b"}]}));
        assert_eq!(split[1], json!({"host":"local","files":[{"file_path":"/etc/hosts"}]}));

        let error = |name: &str, input: Value| remote.host_error(name, &input);
        assert!(error("Read", json!({"file_path":"a","host":"local"})).unwrap().contains("absolute"));
        assert!(error("Glob", json!({"pattern":"*","host":"local"})).unwrap().contains("absolute"));
        assert!(error("Glob", json!({"searches":[{"pattern":"*","host":"here"}]})).unwrap().contains("must be"));
        assert!(error("Read", json!({"file_path":"/a","host":"local"})).is_none());
        for input in [
            json!({"code":"browserUse.saveToVault()","host":"remote"}),
            json!({"code":"browserUse.openLoginLink()","host":"remote"}),
            json!({"code":"1","args":{"p":["vault://a/b"]},"host":"remote"}),
        ] {
            assert!(error("Browser", input.clone()).is_some(), "{input}");
        }
        let catalog = remote.builtin_catalog();
        let named = |name: &str| catalog.iter().find(|tool| tool.name == name).unwrap().input_schema.to_string();
        assert!(named("Read").matches("\"host\"").count() == 2 && !named("Write").contains("\"host\""));

        // A local project knows no second computer.
        let local = executor(&data);
        assert!(local.host_error("Read", &json!({"file_path":"a","host":"local"})).is_none());
        let catalog = local.builtin_catalog();
        let mut both = catalog.iter().filter(|tool| takes_host(&tool.name));
        assert!(both.all(|tool| tool.input_schema["properties"].get("host").is_none()));
    }

    #[test]
    fn a_missing_path_names_the_host_but_found_text_does_not() {
        let named = |result| match name_host(result, "box") {
            Ok(value) => value["content"].as_str().unwrap().contains("`box`"),
            Err(error) => error.to_string().contains("`box`"),
        };
        assert!(named(Err(anyhow!("Directory does not exist: /a"))));
        assert!(!named(Err(anyhow!("no connection"))));
        assert!(named(Ok(json!({"content":"[1] pattern=\"*\" path=\"/a\"\nError: Directory does not exist: /a"}))));
        assert!(!named(Ok(json!({"content":"a.txt\nFile not found: quoted in a file"}))));
        assert!(named(Ok(json!({"content":"File not found: /a","is_error":true}))));
    }

    #[test]
    fn a_browser_failure_keeps_its_kind_across_the_connection() {
        use crate::tools::browser::{classify_failure, pack_failure, unpack_failure, BrowserFailure};
        let (lost, checked) = unpack_failure("The SSH connection closed");
        assert_eq!((classify_failure(&lost), checked), (Some(BrowserFailure::OutcomeUnknown), false));
        let (known, checked) = unpack_failure(&pack_failure(&anyhow!("bad script"), true));
        assert_eq!((classify_failure(&known), checked), (None, true));
        assert!(known.to_string().contains("bad script"));
    }

    #[test]
    fn parts_of_a_read_are_joined_in_order() {
        let failed = |text: &str| Err(anyhow!(format!("{:#}", part(text, false))));
        let joined = join_reads(&json!({}), vec![Ok(part("a", true)), failed("b"), Ok(part("c", true))]).unwrap();
        assert_eq!(joined["content"], "a\n\nb\n\nc");
        assert_eq!(joined["files"].as_array().unwrap().len(), 3);
        assert_eq!((&joined["is_error"], &joined["partial_success"]), (&json!(false), &json!(true)));

        let error = join_reads(&json!({}), vec![failed("a"), failed("b")]).unwrap_err().to_string();
        assert_eq!(serde_json::from_str::<Value>(&error).unwrap()["is_error"], true);
        let lost = join_reads(&json!({}), vec![Ok(part("a", true)), Err(anyhow!("no connection"))]);
        assert_eq!(lost.unwrap_err().to_string(), "no connection");

        let long = "x".repeat(crate::tools::read::MAX_TEXT_BYTES);
        let both = || vec![Ok(part(&long, true)), Ok(part("b", true))];
        assert!(join_reads(&json!({}), both()).is_err());
        assert!(join_reads(&json!({"allow_large":true}), both()).is_ok());
    }
}
