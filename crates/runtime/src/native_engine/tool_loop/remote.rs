//! Tool calls of a remote project: the local side that sends a call to the
//! host, and the host's side that runs it with the ordinary tool code.
use super::*;
use crate::remote_project::{place, protocol::Work, unavailable, Place};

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
        if place(name) != Place::Remote || self.memory_target(name, input).is_ok_and(|t| t.is_some()) {
            return None;
        }
        if matches!(name, "Read" | "Grep" | "Glob" | "ListDir") {
            let root = self.search_config_path.as_deref().and_then(crate::data_layout::data_root_of);
            let mut paths = crate::tools::read::requested_paths(input);
            paths.extend(input["path"].as_str());
            let own = |path: &&str| {
                let path = std::path::Path::new(path);
                root.is_some_and(|root| {
                    path.starts_with(root)
                        && !path.starts_with(root.join("remote"))
                        && !path.starts_with(root.join("remote-agent"))
                        && path.exists()
                })
            };
            if !paths.is_empty() && paths.iter().all(own) {
                return None;
            }
        }
        Some(project)
    }

    pub(super) async fn run_remote(
        &self,
        project: &crate::remote_project::Project,
        name: &str,
        input: &Value,
        approved: bool,
    ) -> Result<Value> {
        let mut input = project.remote_input(input);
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
        };
        let session = self.conv_id.clone();
        if name != "Bash" || input["detach"] == true {
            return crate::remote_project::call(project, session.as_deref(), work(input), None).await;
        }
        anyhow::ensure!(
            input["interaction"].is_null(),
            "interaction is not available for commands on a remote host yet"
        );
        anyhow::ensure!(
            input["dangerouslyDisableSandbox"] != true || approved,
            "This command needs approval"
        );
        // The task, its logs and its completion notice belong to this computer.
        // The host only runs the command, for as long as it is wanted.
        let shell = crate::tools::background_shell::RemoteShell::take(&mut input)?;
        let (project, work) = (project.clone(), work(input));
        let result = shell
            .run(move |logs| async move {
                crate::remote_project::call(&project, session.as_deref(), work, Some(logs)).await
            })
            .await?;
        // Failure text is the same JSON a local command produces.
        if result["backgrounded"] != true && result["success"] == false {
            return Err(anyhow!(serde_json::to_string_pretty(&result)?));
        }
        Ok(result)
    }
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
        anyhow::ensure!(place(name) == Place::Remote, "{name} does not run on a remote host");
        self.permissions.set_mode(crate::services::session_permission_mode::parse(mode)?);
        if let Some(error) = self.files.lock().await.unread_file_error(name, input) {
            anyhow::bail!("{error}");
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
