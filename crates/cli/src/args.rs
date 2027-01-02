//! Terminal commands migrated from the former CLI, now backed by deepseek-code-runtime.
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Continuation {
    Goal,
    Resume,
    Delegation,
    McpPrompt,
    Scheduled,
}

impl Continuation {
    pub fn worker_argument(self) -> &'static str {
        match self {
            Self::Goal => "--generated-continuation=goal",
            Self::Delegation => "--generated-continuation=delegation",
            Self::McpPrompt => "--generated-continuation=mcp-prompt",
            Self::Scheduled => "--generated-continuation=scheduled",
            Self::Resume => "--generated-continuation=resume",
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "dcl",
    version = crate::VERSION,
    args_override_self = true,
    disable_help_subcommand = true,
    about = "DeepSeek Code — standalone CLI using the Desktop engine",
    after_help = "Manage project aliases with /alias inside an interactive session. There is no dcl alias subcommand."
)]
pub struct Cli {
    /// Run initialization hooks before starting the session.
    #[arg(long, conflicts_with = "maintenance")]
    pub init: bool,
    /// Run initialization hooks and exit without a model request.
    #[arg(long, conflicts_with = "maintenance")]
    pub init_only: bool,
    /// Run maintenance hooks before starting the session.
    #[arg(long)]
    pub maintenance: bool,
    /// Initial prompt; piped stdin is appended in non-interactive mode.
    pub prompt: Option<String>,
    /// Attach to an app-server: --remote ENDPOINT [--remote-auth-token-env NAME] resume THREAD_ID.
    #[arg(long, requires = "remote_thread", conflicts_with_all = ["resume", "continue_session"])]
    pub remote: Option<String>,
    /// Environment variable containing the loopback WebSocket bearer token.
    #[arg(long, requires = "remote", value_name = "NAME")]
    pub remote_auth_token_env: Option<String>,
    // Keep `dcl resume` a local prompt, not a new top-level command.
    #[arg(hide = true, requires = "remote")]
    pub remote_thread: Option<String>,
    /// Origin of the positional prompt forwarded to this process.
    #[arg(long, default_value = "typed")]
    pub prompt_origin: deepseek_code_core::services::background_sessions::PromptOrigin,
    #[command(subcommand)]
    pub command: Option<Commands>,
    /// Project directory (defaults to the current directory).
    #[arg(short = 'C', long, global = true)]
    pub path: Option<PathBuf>,
    /// Work on a folder of another host: its files, commands and skills are used there,
    /// while models, web search and the conversation stay on this computer. HOST is a
    /// saved connection, an alias from ~/.ssh/config or user@host. Without a value, choose one.
    #[arg(long, value_name = "HOST[:FOLDER]", num_args = 0..=1, default_missing_value = "", conflicts_with_all = ["path", "resume", "remote"])]
    pub ssh: Option<String>,
    /// Data directory shared with Desktop; defaults to ~/.deepseek-code.
    #[arg(long, env = "DEEPSEEK_CODE_DATA_DIR", global = true)]
    pub data_dir: Option<PathBuf>,
    /// Local coordination root; the environment is read separately so the
    /// explicit-over-environment precedence stays testable.
    ///
    /// Kept as an OS string: a native path need not be valid UTF-8, and the
    /// resolver never converts it to text.
    #[arg(long, global = true, value_parser = clap::value_parser!(std::ffi::OsString))]
    pub coordination_dir: Option<std::ffi::OsString>,
    /// Exact model ID, alias, or provider::model (overrides DC_MODEL).
    #[arg(short, long, global = true)]
    pub model: Option<String>,
    /// Provider ID (overrides DC_PROVIDER).
    #[arg(long, global = true)]
    pub provider: Option<String>,
    /// Allow the explicitly configured lightweight-model router for a new conversation.
    #[arg(long, conflicts_with_all=["provider", "model", "resume", "continue_session"])]
    pub auto_route: bool,
    /// Temporary endpoint (overrides DC_BASE_URL); supply its key via --api-key-env.
    #[arg(long, global = true)]
    pub base_url: Option<String>,
    /// Native adapter selected by the managed child's launcher.
    #[arg(long, hide = true, requires_all = ["provider", "base_url", "api_format"])]
    pub bound_builtin: Option<String>,
    /// Environment variable containing the API key (avoid secrets in arguments).
    #[arg(long, global = true)]
    pub api_key_env: Option<String>,
    #[arg(long, value_enum, global = true)]
    pub api_format: Option<ApiFormatArg>,
    /// Run once, stream the answer to stdout, then exit.
    #[arg(long, global = true)]
    pub print: bool,
    /// Run once (short form of --print, before any subcommand).
    #[arg(short = 'p')]
    pub print_short: bool,
    #[arg(long, global = true)]
    pub no_interactive: bool,
    /// Non-interactive mode (short form, before any subcommand).
    #[arg(short = 'n')]
    pub no_interactive_short: bool,
    #[arg(long, value_enum, default_value = "text", global = true)]
    pub output_format: OutputFormat,
    /// Read plain text or newline-delimited SDK user messages from stdin.
    #[arg(long, value_enum, default_value = "text", global = true)]
    pub input_format: InputFormat,
    /// Echo accepted SDK user envelopes, including their UUIDs.
    #[arg(long, global = true)]
    pub replay_user_messages: bool,
    /// Add reference `stream_event` partial-message frames to stream-json output.
    #[arg(long, global = true)]
    pub include_partial_messages: bool,
    /// Route tool approvals to the SDK host; only `stdio` is supported.
    #[arg(long, global = true, value_parser = ["stdio"])]
    pub permission_prompt_tool: Option<String>,
    /// The app-server owns pending approvals for the lifetime of the turn.
    #[arg(long, hide = true, requires = "permission_prompt_tool")]
    pub durable_approvals: bool,
    /// Maximum turns for each submitted user message, counting the ones that
    /// continue automatically for a goal or finished background work (default: unlimited).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..), global = true)]
    pub max_turns: Option<u32>,
    /// Maximum model requests for each submitted user message (default: unlimited).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..), global = true)]
    pub max_requests: Option<u32>,
    /// Require a provider-enforced JSON result matching this JSON Schema string.
    #[arg(long, global = true)]
    pub json_schema: Option<String>,
    #[arg(long, value_enum, default_value = "auto", global = true)]
    pub permission_mode: PermissionModeArg,
    #[arg(skip)]
    pub permission_mode_explicit: bool,
    /// The frontend submitted a generated continuation to this worker.
    #[arg(long, hide = true, requires = "resume", value_enum, num_args = 0..=1, require_equals = true, default_missing_value = "goal")]
    pub generated_continuation: Option<Continuation>,
    /// Original user text when a worker receives expanded model-facing content.
    #[arg(long, hide = true, requires = "resume", allow_hyphen_values = true)]
    pub original_user_input: Option<String>,
    /// Literal alias call for admission by the executing worker.
    #[arg(long, hide = true, requires = "resume", allow_hyphen_values = true)]
    pub project_alias_input: Option<String>,
    /// Run /continue once in the replacement interactive frontend.
    #[arg(long, hide = true, requires = "resume")]
    pub restart_continue: bool,
    /// Bind automatic goal resumption to the run that requested the restart.
    #[arg(long, hide = true, requires = "restart_continue")]
    pub restart_goal_id: Option<String>,
    /// The generation observed by the terminal requesting a process transfer.
    #[arg(long, hide = true, requires = "resume")]
    pub binding_generation: Option<u64>,
    #[arg(skip)]
    pub observed_generation: Option<u64>,
    #[arg(skip)]
    launch_options: Vec<(String, std::ffi::OsString)>,
    /// Session role: agent (default), router for Super Agent, or supervisor for
    /// Checkpoint. It is independent of the permission mode and is kept on
    /// resume. `/orchestration` changes it in a session.
    #[arg(long, value_enum, global = true)]
    pub role: Option<RoleArg>,
    /// Bypass interactive permission prompts; explicit deny rules still apply.
    #[arg(long, global = true, conflicts_with = "permission_mode")]
    pub dangerously_skip_permissions: bool,
    /// Compatibility flag: bypass switching is available by default.
    #[arg(long, global = true, default_value_t = true)]
    pub allow_dangerously_skip_permissions: bool,
    /// Full Access: bypass mode that also ignores deny rules and runs commands
    /// outside the sandbox. Only for disposable machines.
    #[arg(long, visible_alias = "yolo", global = true)]
    pub full_access: bool,
    /// Sandbox mode for this launch, overriding sandbox.mode in settings.
    #[arg(long, global = true, value_name = "MODE", value_parser = ["read-only", "workspace-write", "danger-full-access"])]
    pub sandbox: Option<String>,
    /// Record model HTTP requests and responses or logical WebSocket exchanges (not raw frames) in the data directory.
    #[arg(long, global = true)]
    pub record_requests: bool,
    /// Allow matching tools without confirmation for this launch; deny and Plan still apply.
    #[arg(long, visible_alias = "allowedTools", num_args = 1.., global = true)]
    pub allowed_tools: Vec<String>,
    /// Deny matching tools for this launch, including in bypass mode.
    #[arg(long, visible_alias = "disallowedTools", num_args = 1.., global = true)]
    pub disallowed_tools: Vec<String>,
    #[arg(short = 'r', long, global = true)]
    pub resume: Option<String>,
    #[arg(long, hide = true, requires = "resume")]
    pub watch_request: Option<String>,
    /// Continue the most recently updated conversation in this project.
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    pub continue_session: bool,
    /// Copy the resumed conversation into a new session before continuing.
    #[arg(long, global = true)]
    pub fork_session: bool,
    /// UUID for a new conversation; existing IDs must be resumed explicitly.
    #[arg(long, conflicts_with_all=["resume", "continue_session", "fork_session"], value_parser=parse_session_id)]
    pub session_id: Option<String>,
    /// Enable experimental agent teams (TeamCreate/TeamDelete/TeamSpawn).
    #[arg(long = "agent-teams", global = true)]
    pub agent_teams: bool,
    /// Create an isolated managed Git worktree; omit NAME to generate one.
    #[arg(short='w',long,num_args=0..=1,default_missing_value="",conflicts_with_all=["resume","continue_session","fork_session"])]
    pub worktree: Option<String>,
    /// Human-readable title saved with this conversation.
    #[arg(long)]
    pub name: Option<String>,
    /// Additional trusted working directory. May be repeated.
    #[arg(long)]
    pub add_dir: Vec<PathBuf>,
    /// Connect automatically when exactly one editor extension matches the workspace.
    #[arg(long)]
    pub ide: bool,
    /// Flat terminal output without borders, animation, mouse capture or fullscreen.
    #[arg(long)]
    pub ax_screen_reader: bool,
    /// Enable diagnostics; optionally select categories (api,hooks,mcp,lsp,skills,permissions,cli).
    #[arg(short='d',long,num_args=0..=1,default_missing_value="")]
    pub debug: Option<String>,
    /// Append redacted diagnostics to this UTF-8 log file.
    #[arg(long)]
    pub debug_file: Option<PathBuf>,
    #[arg(long, value_parser = deepseek_code_core::native_engine::effort::LEVELS, global = true)]
    pub effort: Option<String>,
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..), global = true)]
    pub max_tokens: Option<u32>,
    /// Qualified selection that owns the snapshot supplied by the workflow runner.
    #[arg(long, hide = true)]
    pub worker_model_snapshot: Option<String>,
    #[arg(long, global = true)]
    pub system_prompt: Option<String>,
    /// Read a UTF-8 system prompt from a file.
    #[arg(long, global = true, conflicts_with = "system_prompt")]
    pub system_prompt_file: Option<PathBuf>,
    /// Append instructions to the supplied system prompt.
    #[arg(long, global = true)]
    pub append_system_prompt: Option<String>,
    /// Append UTF-8 instructions from a file after the supplied system prompt.
    #[arg(long, global = true, conflicts_with = "append_system_prompt")]
    pub append_system_prompt_file: Option<PathBuf>,
    #[arg(short, long, global = true)]
    pub verbose: bool,
    #[arg(long)]
    pub info: bool,
}

fn parse_session_id(value: &str) -> Result<String, String> {
    uuid::Uuid::parse_str(value)
        .map(|id| id.to_string())
        .map_err(|_| "Session ID must be a UUID".into())
}

impl Cli {
    pub fn try_parse_with_mode_source<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        use clap::{CommandFactory, FromArgMatches};
        let mut args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
        // Accept the launcher spelling while retaining clap's subcommand validation.
        if let Some(index) = args
            .iter()
            .take_while(|arg| *arg != "--")
            .position(|arg| arg == "--rc")
        {
            args[index] = "remote-control".into();
        }
        let mut command = Self::command();
        // clap normally echoes unexpected argv values, including a misplaced secret.
        let vault = args.iter().any(|arg| {
            arg == "vault" || arg.to_str().is_some_and(crate::vault_panel::is_command)
        });
        let matches = command.try_get_matches_from_mut(args).map_err(|error| {
            if vault && error.use_stderr() {
                clap::Error::raw(error.kind(), "Usage: dcl vault [list|get|exists|status|audit|run|add|update|delete]. See dcl vault --help. Enter credentials only in the terminal panel.\n")
            } else {
                error
            }
        })?;
        let mut cli = Self::from_arg_matches(&matches)?;
        cli.permission_mode_explicit =
            matches.value_source("permission_mode") == Some(clap::parser::ValueSource::CommandLine);
        // Let clap identify option values and aliases. A raw argv scan cannot
        // distinguish a positional prompt from a matching option value, or
        // reliably handle attached short values and repeated options.
        for arg in command.get_arguments().filter(|arg| !arg.is_positional()) {
            let id = arg.get_id().as_str();
            if matches.value_source(id) != Some(clap::parser::ValueSource::CommandLine) {
                continue;
            }
            let flag = if let Some(long) = arg.get_long() {
                format!("--{long}")
            } else if let Some(short) = arg.get_short() {
                format!("-{short}")
            } else {
                continue;
            };
            if matches!(arg.get_action(), clap::ArgAction::SetTrue) {
                if matches.get_flag(id) {
                    cli.launch_options.push((id.into(), flag.into()));
                }
            } else if let Some(values) = matches.get_raw(id) {
                for value in values {
                    let mut option = std::ffi::OsString::from(&flag);
                    option.push("=");
                    option.push(value);
                    cli.launch_options.push((id.into(), option));
                }
            }
        }
        Ok(cli)
    }
    pub(crate) fn changes_binding(&self) -> bool {
        self.binding_generation.is_none() && self.launch_options.iter().any(|(id, _)| matches!(id.as_str(), "provider" | "model"))
    }

    pub(crate) fn observes_binding(&self, resumed: bool) -> bool {
        resumed && !self.fork_session && !self.changes_binding()
    }

    fn binding_option(id: &str) -> bool {
        matches!(
            id,
            "model"
                | "provider"
                | "base_url"
                | "api_format"
                | "api_key_env"
                | "max_tokens"
                | "effort"
                | "bound_builtin"
                | "binding_generation"
        )
    }

    pub(crate) fn discard_binding_options(&mut self) {
        self.model = None;
        self.provider = None;
        self.base_url = None;
        self.api_format = None;
        self.api_key_env = None;
        self.max_tokens = None;
        self.effort = None;
        self.bound_builtin = None;
        self.launch_options
            .retain(|(id, _)| !Self::binding_option(id));
    }

    pub fn launch_options(&self, omit: &[&str]) -> Vec<std::ffi::OsString> {
        self.launch_options
            .iter()
            .filter(|(id, _)| !omit.contains(&id.as_str()))
            .map(|(_, option)| option.clone())
            .collect()
    }
    pub fn parse_with_mode_source() -> Result<Self, clap::Error> {
        Self::try_parse_with_mode_source(std::env::args_os())
    }
    pub fn normalize(&mut self) {
        // Workers get --full-access with the mode in use, which may be another.
        if self.dangerously_skip_permissions || (self.full_access && !self.permission_mode_explicit)
        {
            self.permission_mode = PermissionModeArg::Bypass;
        }
        // Starting in bypass keeps it in the Shift+Tab cycle, as in the reference CLI.
        if matches!(self.permission_mode, PermissionModeArg::Bypass) {
            self.allow_dangerously_skip_permissions = true;
        }
    }
    pub fn response_schema(&self) -> anyhow::Result<Option<serde_json::Value>> {
        use anyhow::Context;
        self.json_schema
            .as_ref()
            .map(|text| {
                let schema = serde_json::from_str(text)
                    .context("--json-schema must be a valid JSON Schema string")?;
                deepseek_code_core::structured_output::validate_schema(&schema)?;
                Ok(schema)
            })
            .transpose()
    }

    pub fn system_prompt_text(&self) -> anyhow::Result<String> {
        use anyhow::Context;
        let mut prompt = match &self.system_prompt_file {
            Some(path) => std::fs::read_to_string(path)
                .with_context(|| format!("Cannot read UTF-8 system prompt: {}", path.display()))?,
            None => self.system_prompt.clone().unwrap_or_default(),
        };
        if let Some(append) = &self.append_system_prompt {
            if !prompt.is_empty() && !append.is_empty() {
                prompt.push_str("\n\n");
            }
            prompt.push_str(append);
        }
        if let Some(path) = &self.append_system_prompt_file {
            let append = std::fs::read_to_string(path).with_context(|| {
                format!(
                    "Cannot read UTF-8 appended system prompt: {}",
                    path.display()
                )
            })?;
            if !prompt.is_empty() && !append.is_empty() {
                prompt.push_str("\n\n");
            }
            prompt.push_str(&append);
        }
        Ok(prompt)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Text,
    Json,
    StreamJson,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InputFormat {
    Text,
    StreamJson,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ApiFormatArg {
    Anthropic,
    Openai,
}
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PermissionModeArg {
    #[value(alias = "default", alias = "ask_permissions", alias = "ask_permission")]
    Ask,
    #[value(alias = "acceptEdits", alias = "accept_edits", alias = "edits")]
    AcceptEdits,
    #[value(alias = "plan_mode")]
    Plan,
    #[value(
        alias = "bypassPermissions",
        alias = "bypass_permissions",
        alias = "always_allow",
        alias = "alwaysallow",
        alias = "zh"
    )]
    Bypass,
    #[value(alias = "dontAsk", alias = "dont_ask")]
    DontAsk,
    /// Automatic permission checks with an optional classifier.
    Auto,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum RoleArg {
    /// A regular Agent session (default).
    Agent,
    /// A Super Agent Router that schedules Coder, Tester and Reviewer sessions.
    Router,
    /// A Checkpoint Supervisor that plans and checks the work of one Operator.
    Supervisor,
}

impl From<RoleArg> for deepseek_code_core::super_agent::Role {
    fn from(value: RoleArg) -> Self {
        match value {
            RoleArg::Agent => Self::Agent,
            RoleArg::Router => Self::Router,
            RoleArg::Supervisor => Self::Supervisor,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Check repository project knowledge files without starting a session.
    Doctor {
        #[command(subcommand)]
        action: DoctorCommands,
    },
    /// List recorded HTTP requests and logical WebSocket exchanges for a session (plain text).
    Requests {
        session_id: String,
        /// Print the body of the request with this number instead of the list.
        #[arg(long, value_name = "NUMBER")]
        show: Option<u64>,
    },
    /// Sign in to an account on a dc-server and chat with it: server login URL | status | logout | chat [PROMPT].
    Server {
        #[command(subcommand)]
        action: ServerCommands,
    },
    /// Manage this application's Anthropic account without provider setup.
    Auth {
        #[command(subcommand)]
        action: AuthCommands,
    },
    Learning {
        #[command(subcommand)]
        action: crate::migration::LearningCommands,
    },
    Performance {
        #[command(subcommand)]
        action: crate::migration::PerformanceCommands,
    },
    Project {
        #[command(subcommand)]
        action: crate::migration::ProjectCommands,
    },
    Cron {
        #[command(subcommand)]
        action: crate::migration::CronCommands,
    },
    /// Manage durable event triggers for existing sessions.
    Watch {
        #[command(subcommand)]
        action: crate::watch::Action,
    },
    /// Explicit maintenance commands for session task storage.
    Tasks {
        #[command(subcommand)]
        action: TasksCommands,
    },
    /// Manage SIP lines, speech models and individual phone calls.
    Phone {
        #[command(subcommand)]
        action: crate::phone::Action,
    },
    /// Built-in IM channel management (`dcl im` shows status; `dcl im login|run|disconnect`).
    Im {
        /// Output status as JSON when invoked without a subcommand (`dcl im --json`).
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        action: Option<ImCommands>,
    },
    /// Native Rust Computer Use server and tool runner (`dcl cua mcp` | `dcl cua call`).
    Cua {
        #[command(subcommand)]
        action: CuaCommands,
    },
    /// Internal: run a Workflow script started by the Workflow tool.
    #[command(hide = true)]
    WorkflowRun {
        #[arg(long)]
        script: PathBuf,
        #[arg(long)]
        run_dir: PathBuf,
        #[arg(long)]
        args_json: Option<String>,
        #[arg(long)]
        resume_dir: Option<PathBuf>,
        /// JSON array of arguments that start each agent's `dcl -p`.
        #[arg(long)]
        agent_args: String,
        #[arg(long, default_value_t = 4)]
        concurrency: usize,
    },
    Ssh {
        config: PathBuf,
        operation: PathBuf,
        #[arg(long)]
        yes: bool,
    },
    Remote {
        request: PathBuf,
        #[arg(long)]
        yes: bool,
    },
    /// Drive a session shared by another dcl with `/remote-control listen`.
    #[command(alias = "rc")]
    RemoteControl {
        #[command(subcommand)]
        action: RemoteControlCommands,
    },
    /// Show language server status or install one: lsp [status] | lsp install LANGUAGE [--yes].
    Lsp {
        action: Option<String>,
        language: Option<String>,
        #[arg(long)]
        yes: bool,
    },
    /// Initialize Node.js, Python or CodeGraph for this platform.
    InitEnv {
        #[arg(value_parser = ["node", "python", "codegraph", "all"])]
        target: String,
        #[arg(long)]
        dry_run: bool,
    },
    Help {
        #[arg(long)]
        topic: Option<String>,
        command: Vec<String>,
    },
    /// Install and run versioned Node.js/Python plugin bundles.
    Plugin {
        #[command(subcommand)]
        action: PluginCommands,
    },
    /// Check a real update manifest; does not install or execute downloads.
    Update {
        #[arg(long, env = "CLAUDE_UPDATE_MANIFEST")]
        url: String,
    },
    /// Bounded HTTP diagnostics, using a temporary local server by default.
    StressTest {
        #[arg(short = 'c', long, default_value_t = 4)]
        concurrency: usize,
        #[arg(short = 'i', long, default_value_t = 10)]
        iterations: usize,
        #[arg(long)]
        endpoint: Option<String>,
        #[arg(long)]
        allow_remote: bool,
    },
    /// Run a named agent through the shared session, tools, and permissions.
    Agent {
        #[arg(long, default_value = "general")]
        agent_type: String,
        #[arg(short, long)]
        prompt: String,
    },
    /// Browse the agent command center, or manage agent definitions.
    Agents {
        #[command(subcommand)]
        action: Option<AgentCommands>,
    },
    MagicDocs {
        #[command(subcommand)]
        action: MagicCommands,
    },
    /// Manage project Markdown with `memory files`; other subcommands access the legacy archive.
    Memory {
        #[command(subcommand)]
        action: MemoryCommands,
    },
    /// Capture real microphone audio or transcribe a recording with the configured backend.
    Voice {
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(short = 'p', long)]
        push_to_talk: bool,
        #[arg(long)]
        continuous: bool,
        /// Send each transcript through the current shared engine session.
        #[arg(long)]
        send: bool,
    },
    /// Use `local` to install offline speech recognition, or a remote URL.
    VoiceConfig {
        endpoint: String,
        /// Local: tinyasr (~75 MB), whisper (~190 MB) qwen3-asr (~925 MB) or qwen3-asr-1.7b (~1.6 GB, most accurate). Remote: provider model (default whisper-1).
        #[arg(long)]
        model: Option<String>,
        #[arg(long, default_value = "VOICE_API_KEY")]
        credential: String,
        /// Local: auto (default), zh, en. Remote: provider-specific language code.
        #[arg(long)]
        language: Option<String>,
    },
    /// Show or change the OpenAI models that recognize and make speech in Discord and phone calls.
    /// A new model is tried with your key before it is saved, which costs a fraction of a cent.
    SpeechModels {
        /// gpt-transcribe (default), gpt-4o-transcribe, gpt-4o-mini-transcribe or whisper-1.
        #[arg(long, value_name = "MODEL")]
        recognition: Option<String>,
        /// gpt-realtime-2.1-mini (default), gpt-realtime-2.1, gpt-realtime-2, gpt-realtime-1.5 or gpt-realtime.
        #[arg(long, value_name = "MODEL")]
        voice: Option<String>,
        /// Go back to the defaults.
        #[arg(long, conflicts_with_all = ["recognition", "voice"])]
        reset: bool,
    },
    TeamSync {
        #[command(subcommand)]
        action: TeamCommands,
    },
    Services {
        #[command(subcommand)]
        action: ServiceCommands,
    },
    /// Start an interactive session; `rust` remains a legacy alias.
    #[command(alias = "rust")]
    Repl {
        #[arg(short, long)]
        prompt: Option<String>,
    },
    /// Serve the Agent Client Protocol (ACP) over stdio for editors and remote clients.
    Acp,
    /// Serve the app-server protocol over stdio (default) or a local WebSocket.
    AppServer {
        /// unix:///absolute/path in a private directory, or ws://127.0.0.1:PORT with token auth.
        #[arg(long)]
        listen: Option<String>,
        #[arg(long, value_parser = ["capability-token"], requires_all = ["listen", "ws_token_sha256"])]
        ws_auth: Option<String>,
        /// Hex SHA-256 of the bearer token, never the token itself.
        #[arg(long, requires = "ws_auth")]
        ws_token_sha256: Option<String>,
        /// Accepted for Codex CLI compatibility (e.g. `-c thread_unload_delay_secs=0` from ds-harness-remote).
        #[arg(short = 'c', long = "config", value_name = "KEY=VALUE")]
        config_overrides: Vec<String>,
    },
    /// Execute one coding task with the shared tool loop.
    Query {
        #[arg(short, long)]
        prompt: Option<String>,
    },
    Config {
        #[command(subcommand)]
        action: ConfigCommands,
    },
    Mcp {
        #[command(subcommand)]
        action: McpCommands,
    },
    /// Manage credentials locally. Pass only public names and references, never values.
    #[command(after_help = "Queries support --json. Management requires a local terminal. Enabled entries allow any program to use their values.")]
    Vault {
        #[command(subcommand)]
        action: Option<crate::vault_panel::Command>,
    },
    /// The native Browser: diagnostics and persistent profiles.
    Browser {
        #[command(subcommand)]
        action: BrowserCommands,
    },
    /// Manage and switch modes (MCP server and skill profiles).
    Mode {
        #[command(subcommand)]
        action: Option<ModeCommands>,
    },
    Skills {
        #[command(subcommand)]
        action: SkillsCommands,
    },
    /// List or inspect persistent sessions shared with Desktop.
    Sessions {
        #[command(subcommand)]
        action: SessionCommands,
    },
    /// Create project instruction directories without overwriting files.
    Init {
        #[arg(short, long)]
        name: Option<String>,
    },
    /// Run a built-in read-only workspace tool (`glob`, `grep`, or `read`).
    Tool {
        /// Tool name: glob, read, or rg.
        #[arg(value_parser = ["glob", "read", "rg"])]
        name: String,
        /// Arguments forwarded to the tool (pass `--help` for tool-specific flags).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run a command in the built-in Rust `brush` POSIX/Bash shell.
    Brush {
        /// Shell flags and command, e.g. `-o pipefail -c "echo hello"`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run one bundled coreutils/findutils utility (busybox-style).
    Applet {
        /// Utility name, e.g. `ls`, `head`, or `xargs`.
        name: String,
        /// Arguments forwarded to the utility (pass `--help` for its options).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Debug, Subcommand, Clone)]
pub enum ImCommands {
    /// Login / configure a built-in IM channel (`wechat`, `feishu`, `lark`, `dingtalk`, `telegram`, `slack`, `discord`, `qq`, `hula`) and show updated status.
    Login {
        /// Channel identifier: `wechat` (QR), `feishu`, `lark`, `dingtalk`, `telegram`, `slack`, `discord` (hidden Bot Token prompt or stdin, never --token), `hula`, or `qq` (QR, or --app-id/--app-secret).
        #[arg(default_value = "wechat")]
        channel: String,
        /// App ID (`feishu` / `lark` / `qq`) or App Key (`dingtalk`).
        #[arg(long)]
        app_id: Option<String>,
        /// App Secret (`feishu` / `lark` / `dingtalk` / `qq`). Better set DCL_IM_<CHANNEL>_APP_SECRET, e.g. DCL_IM_LARK_APP_SECRET: arguments are visible to other local processes.
        #[arg(long)]
        app_secret: Option<String>,
        /// HuLa server origin, e.g. https://chat.example.org (HTTP only for loopback).
        #[arg(long)]
        server: Option<String>,
        /// Bot token (`telegram`, `hula`; `slack`: xoxb-). Prefer DCL_IM_TELEGRAM_TOKEN / DCL_IM_HULA_TOKEN / DCL_IM_SLACK_TOKEN.
        #[arg(long)]
        token: Option<String>,
        /// App-Level Token with connections:write (`slack`, xapp-). Or set DCL_IM_SLACK_APP_TOKEN.
        #[arg(long)]
        app_token: Option<String>,
        /// Optional bot username (`telegram`) or robot code (`dingtalk`).
        #[arg(long)]
        robot_code: Option<String>,
        /// Optional custom robot webhook URL (`dingtalk`).
        #[arg(long)]
        webhook_url: Option<String>,
        /// Optional friendly display name / alias for this account (e.g. "Work WeChat").
        #[arg(long)]
        name: Option<String>,
    },
    /// Set a friendly display name / alias for an existing IM account.
    Rename {
        /// Channel identifier (`wechat`, `feishu`, `lark`, `dingtalk`, `telegram`, `slack`, `discord`, `qq`, `hula`).
        channel: String,
        /// Account ID to rename (see `dcl im`).
        account_id: String,
        /// Friendly nickname / alias.
        name: String,
    },
    /// Show or change who may use a channel. Without a list, everyone who can reach the bot may.
    Allow {
        /// Channel identifier (`wechat`, `feishu`, `lark`, `dingtalk`, `telegram`, `slack`, `discord`, `qq`, `hula`).
        channel: String,
        /// Sender IDs to add (Discord: the numeric user ID). Omit to show the list.
        sender_ids: Vec<String>,
        /// Remove these sender IDs instead.
        #[arg(long, requires = "sender_ids")]
        remove: bool,
    },
    /// Show or change spoken answers in calls. Allowed users ask aloud by name, for example
    /// "Hey assistant, what did we decide?". Applies from the next call.
    Voice {
        /// Listen and transcribe only.
        #[arg(long, conflicts_with = "on")]
        off: bool,
        #[arg(long)]
        on: bool,
        /// A name to answer to, instead of "assistant". Repeat for several.
        #[arg(long = "name", value_name = "NAME", conflicts_with = "default_name")]
        names: Vec<String>,
        /// Answer to the built-in names again.
        #[arg(long)]
        default_name: bool,
        /// The voice that answers: aiden (default), dylan, eric, ono_anna, ryan, serena, sohee, uncle_fu or vivian on this computer; stella or tide from DeepSeek, or marin, cedar, alloy, ash, ballad, coral, echo, sage, shimmer or verse from OpenAI, which sound more natural and cost a little.
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(deepseek_code_phone::online::all_voices()))]
        voice: Option<String>,
        /// Speaking pace from 0.8 to 1.5. 1 is the voice's natural pace; the default is 1.1.
        #[arg(long)]
        speed: Option<f32>,
        /// PROVIDER::MODEL for spoken answers only. A fast model shortens the wait.
        #[arg(long, conflicts_with = "session_model")]
        model: Option<String>,
        /// Answer with the chat session's own model again.
        #[arg(long)]
        session_model: bool,
        /// Who writes down what people say: `local` (default), or `deepseek` or `openai`, which sends everyone's speech to that company and costs a little.
        #[arg(long, value_parser = ["local", "deepseek", "openai"])]
        recognition: Option<String>,
    },
    /// Run built-in IM channels in the foreground and bridge messages to DeepSeek Code.
    Run {
        /// Save the default workspace for new IM sessions (otherwise use the saved default or current directory).
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Override default model ID for IM sessions.
        #[arg(long)]
        model: Option<String>,
    },
    /// Stop any running `dcl im run` daemon and start a new one.
    Restart {
        /// Save the default workspace for new IM sessions (otherwise use the previous daemon's workspace, saved default or current directory).
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Override default model ID for IM sessions (defaults to previous daemon's model).
        #[arg(long)]
        model: Option<String>,
        /// Start the new `dcl im run` daemon in the background and return immediately.
        #[arg(short = 'd', long)]
        detach: bool,
    },
    /// Show configured built-in IM channels and connection state (same as running `dcl im`).
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Disconnect and remove saved credentials for a built-in IM channel.
    Disconnect {
        #[arg(default_value = "wechat")]
        channel: String,
        /// Optional specific account_id to disconnect (omit to disconnect all accounts on this channel).
        #[arg(long)]
        account: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum TasksCommands {
    /// Import one legacy workspace plan into a session's task store.
    ///
    /// The legacy database is opened read-only; only the selected plan is
    /// imported, explicitly, into the session named by --session. Exit codes:
    /// 0 created or unchanged (including --dry-run), 1 conflict or error,
    /// 2 invalid arguments.
    #[command(group = clap::ArgGroup::new("selector").required(true).multiple(false))]
    ImportPlan {
        /// Workspace that owns .claude/coordination.sqlite3.
        #[arg(long)]
        workspace: PathBuf,
        /// Target session UUID that will own the imported tasks.
        #[arg(long)]
        session: String,
        /// Import this legacy plan ID.
        #[arg(long, group = "selector")]
        plan: Option<String>,
        /// Import the workspace's current plan.
        #[arg(long, group = "selector")]
        current: bool,
        /// Validate and report the planned import without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RemoteControlCommands {
    /// Share a new interactive session with another dcl terminal.
    Listen {
        #[arg(long, default_value = "0.0.0.0")]
        host: std::net::IpAddr,
        #[arg(long, default_value_t = 30086)]
        port: u16,
    },
    /// Connect to HOST[:PORT]; prompts, tools and file changes run on that host.
    Connect {
        address: String,
        /// The token printed by `/remote-control listen`; asked for when omitted.
        #[arg(long, num_args = 0..=1, default_missing_value = "", env = "DCL_REMOTE_CONTROL_TOKEN", hide_env_values = true)]
        token: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ServerCommands {
    /// Sign in to an account on a dc-server; the password is read without echo.
    Login {
        /// The server address, such as https://dc.example.com.
        server: String,
        #[arg(long, short = 'u')]
        username: Option<String>,
        /// Read the password from the first line of standard input.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Sign out on the server and forget the saved session.
    Logout,
    /// Show which server and account this computer is signed in to.
    Status,
    /// Chat with your account on the server; without PROMPT, read prompts line by line.
    Chat {
        prompt: Option<String>,
        /// Continue a conversation instead of starting one.
        #[arg(long)]
        conversation: Option<String>,
        /// Model for this conversation, as provider::model on the server.
        #[arg(long, value_name = "MODEL")]
        chat_model: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AuthCommands {
    Login,
    Logout,
    Status,
}

#[derive(Debug, Subcommand)]
pub enum MemoryCommands {
    /// Manage scoped Markdown memories. Other memory commands access the legacy archive.
    Files {
        #[arg(long, conflicts_with = "project")]
        session: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[command(subcommand)]
        action: FileMemoryCommands,
    },
    /// Consolidate new local memories using the selected model, preserving originals.
    Dream,
    /// Force one consolidation, ignoring automatic time/count gates.
    AutoDream,
    DreamStatus,
    /// Configure automatic consolidation using a saved provider/model.
    DreamConfig {
        #[arg(long)]
        enabled: bool,
        #[arg(long, default_value_t = 24)]
        min_hours: u64,
        #[arg(long, default_value_t = 5)]
        min_memories: usize,
    },
    Status,
    /// List memories, newest first, or search them with a query.
    List {
        query: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Save a memory.
    Add {
        content: String,
        #[arg(long, default_value_t = 0.7)]
        importance: f64,
    },
    /// Replace a memory's text, keeping its importance unless one is given.
    Update {
        id: String,
        content: String,
        #[arg(long)]
        importance: Option<f64>,
    },
    /// Delete one memory.
    Delete {
        id: String,
    },
    /// Clear personal memory only. Requires explicit confirmation.
    Clear {
        #[arg(long)]
        yes: bool,
    },
    /// Export all local memories; never overwrite an existing file.
    Export {
        output: PathBuf,
    },
    /// Import a versioned archive or an old MemoryEntry JSON array.
    Import {
        input: PathBuf,
        #[arg(long)]
        preview: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum MagicCommands {
    ContextConfig {
        project_id: String,
        #[arg(long)]
        enabled: bool,
    },
    ImportLegacy {
        source: PathBuf,
        #[arg(long)]
        preview: bool,
    },
    List,
    Check {
        file: PathBuf,
    },
    /// Generate a persisted preview; leaves the source file unchanged.
    Update {
        id: String,
        #[arg(long)]
        context: String,
    },
    Previews,
    Apply {
        id: String,
        #[arg(long)]
        yes: bool,
    },
    /// Remove tracking and previews only, never document files.
    Clear,
    /// Opt one tracked document into automatic updates from matching personal memory.
    Auto {
        id: String,
        #[arg(long)]
        enabled: bool,
    },
    /// Foreground host for this project; services stop magic-docs stops it.
    Start {
        #[arg(long, default_value_t = 3600)]
        interval: u64,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentCommands {
    /// Preview or import one historical AgentDefinition under an explicit custom ID.
    ImportLegacy {
        source: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long)]
        preview: bool,
    },
    List,
    /// Load a custom JSON definition; source is not modified.
    Import {
        source: PathBuf,
    },
    /// Show or set an agent type's default model; "default" clears it.
    ///
    /// The model is checked when the agent starts, not here: the provider can change.
    Model {
        agent: Option<String>,
        model: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum TeamCommands {
    /// Allow this project to send shared team memories to its selected model.
    Context {
        #[arg(long,action=clap::ArgAction::Set)]
        enabled: bool,
    },
    Status,
    Auth {
        team_id: String,
        #[arg(long, env = "TEAM_SYNC_URL")]
        endpoint: String,
        #[arg(long, default_value = "TEAM_SYNC_TOKEN")]
        credential: String,
    },
    Sync,
    List {
        #[arg(long)]
        include_deleted: bool,
    },
    Create {
        title: String,
        #[arg(short, long)]
        content: String,
        #[arg(short, long)]
        tags: Option<String>,
    },
    Update {
        id: String,
        title: String,
        #[arg(short, long)]
        content: String,
        #[arg(short, long)]
        tags: Option<String>,
    },
    Delete {
        id: String,
    },
    Conflicts,
    Resolve {
        id: String,
        #[arg(long, value_parser = ["local", "remote"])]
        keep: String,
    },
    /// Import an explicit legacy .claude-code/team directory; source and tokens remain untouched.
    ImportLegacy {
        source: PathBuf,
        #[arg(long)]
        preview: bool,
    },
    /// Start a standalone protocol server. Operator supplies a token-to-team JSON map in an environment variable.
    Serve {
        #[arg(long, default_value = "127.0.0.1:0")]
        bind: std::net::SocketAddr,
        #[arg(long, default_value = "TEAM_SERVER_TOKENS")]
        tokens_env: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ServiceCommands {
    Status,
    /// Run a foreground host until Ctrl+C or a stop command from another process.
    Start {
        #[arg(default_value="team-sync",value_parser=["team-sync", "auto-dream"])]
        name: String,
        #[arg(long, default_value_t = 60)]
        interval: u64,
    },
    Stop {
        #[arg(default_value = "team-sync")]
        name: String,
    },
    TeamSync,
    Voice,
}

#[derive(Debug, Subcommand)]
pub enum BrowserCommands {
    /// Where the native Browser's time went: calls, steps, waits, output size,
    /// failures and unknown outcomes. No page content, input or addresses.
    Stats {
        /// A session ID; default: the session that used the Browser last.
        #[arg(long)]
        session: Option<String>,
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// The persistent Browser profiles (sign-ins, cookies, site storage) and
    /// whether each is in use. Their contents are never read.
    Profiles {
        #[arg(long)]
        json: bool,
    },
    /// Delete a persistent Browser profile and everything signed in with it.
    DeleteProfile {
        name: String,
        /// Confirms the deletion; nothing is deleted without it.
        #[arg(long)]
        yes: bool,
    },
    /// Chrome extensions of persistent Browser profiles. Changes apply when
    /// the profile's browser next starts; a temporary profile has none.
    Extensions {
        #[command(subcommand)]
        action: BrowserExtensionCommands,
    },
}

#[derive(Debug, Subcommand)]
pub enum BrowserExtensionCommands {
    /// Each profile's extension settings.
    List {
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Load an unpacked extension folder in a profile (turns extensions on).
    Add {
        #[arg(long)]
        profile: String,
        folder: std::path::PathBuf,
    },
    /// Remove an unpacked extension and its settings from a profile.
    Remove {
        #[arg(long)]
        profile: String,
        /// The extension's folder or ID.
        extension: String,
    },
    /// Turn an extension on.
    Enable {
        #[arg(long)]
        profile: String,
        extension: String,
    },
    /// Turn an extension off (it stays installed).
    Disable {
        #[arg(long)]
        profile: String,
        extension: String,
    },
    /// Allow an extension in a browser that types Vault values. Without it,
    /// Vault calls are refused while an extension is on.
    Trust {
        #[arg(long)]
        profile: String,
        extension: String,
    },
    /// Withdraw `trust`.
    Untrust {
        #[arg(long)]
        profile: String,
        extension: String,
    },
    /// Let a profile run extensions without loading one (for extensions the
    /// person installs from the Chrome Web Store in its browser).
    On {
        #[arg(long)]
        profile: String,
    },
    /// Start a profile without extensions; their settings stay in it.
    Off {
        #[arg(long)]
        profile: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum DoctorCommands {
    /// Report the overview, cards, stale items and uncovered busy directories.
    Knowledge {
        /// Fail if a file is skipped or the overview is stale.
        #[arg(long)]
        strict: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommands {
    /// Show effective saved configuration with credentials redacted.
    Show,
    /// Set model, base_url, api_format, api_key, max_tokens, tools.<name>.enabled|on_demand, or permissions.auto for the CLI provider;
    /// search.api_key, search.base_url, search.model and search.provider configure web search (provider: deepseek, openai, anthropic);
    /// search.antigravity_model selects the Antigravity search model (clear restores gemini-3.1-flash-lite);
    /// fetch.proxy (alias web_fetch.proxy) sets or clears the WebFetch HTTP proxy;
    /// shell.toolDefault, shell.terminalDefault, shell.bashPath, shell.wsl.distribution, shell.wsl.bashPath and python.path select interpreters;
    /// experience.enabled, knowledge.enabled, memory.<scope>_enabled and summarize_long_command_output take true or false;
    /// no_subprocess (true or false) keeps dcl and Desktop from starting programs: no Bash, Git or local MCP servers;
    /// model_tips.enabled takes true or false; model_tips.models lists the models that get extra working tips (comma-separated);
    /// superAgent.agents.<role>.model selects a coder, reviewer or tester model; superAgent.agents.tester.enabled toggles the tester;
    /// assistant_name sets the assistant's name (an empty value restores the default).
    Set { key: String, value: String },
    /// Review or revoke saved plaintext HTTP origin approvals for this user.
    HttpGrants {
        #[command(subcommand)]
        action: HttpGrantCommands,
    },
    /// Remove only the CLI-managed provider and CLI preferences.
    Reset,
    /// Import an old .claude-code/settings.json; the source is read-only.
    ImportLegacy { source: PathBuf },
    /// Show memory prompt switches, or set one scope on or off.
    Memory {
        #[arg(value_parser = ["global", "project", "team", "session", "profile", "deploy", "repositories"])]
        scope: Option<String>,
        #[arg(requires = "scope", value_parser = ["on", "off"])]
        state: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum HttpGrantCommands {
    /// List all saved HTTP grants in this application data directory, including their IDs.
    List,
    /// Remove the grant with this ID (from list); other scopes remain unchanged.
    Revoke { id: i64 },
}

#[derive(Debug, Subcommand)]
pub enum ModeCommands {
    /// List configured modes and highlight the active mode.
    List,
    /// Switch the active mode by ID or name.
    Use { id: String },
    /// Delete a custom mode by ID.
    Delete { id: String },
    /// Switch single items for this project only, over its mode:
    /// `project tool|mcp|skill NAME on|off|inherit`. Without arguments, list them.
    Project { words: Vec<String> },
    /// Show or change how a mode tells the model to use a tool:
    /// `instructions MODE [TOOL [TEXT|default|none]]`.
    Instructions { words: Vec<String> },
}

#[derive(Debug, Subcommand)]
pub enum McpCommands {
    /// Import old settings.json MCP definitions without starting processes.
    ImportLegacy {
        source: PathBuf,
        #[arg(long)]
        preview: bool,
    },
    Hosts,
    Restart {
        name: String,
        #[arg(long)]
        host: Option<String>,
    },
    List,
    /// Show or set an MCP server's state: off, user, on-demand or user-only.
    State {
        server: Option<String>,
        state: Option<String>,
    },
    /// Enable an MCP server (restoring its stored state or defaulting to user).
    Enable {
        name: String,
    },
    /// Disable an MCP server (`off`).
    Disable {
        name: String,
    },
    /// Reconnect (restart) an MCP server.
    Reconnect {
        name: String,
    },
    /// Add a server: `NAME COMMAND [ARGS...]` for stdio, or
    /// `--transport http|sse|ws NAME URL` for a remote server.
    Add {
        /// stdio (default), http, sse or ws.
        #[arg(long, short = 't')]
        transport: Option<String>,
        /// Request header for remote transports, "Name: value"; repeatable.
        #[arg(long = "header", short = 'H')]
        headers: Vec<String>,
        name: String,
        /// The command for stdio, or the server URL for remote transports.
        command: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    Remove {
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum SkillsCommands {
    ImportLegacy {
        source: PathBuf,
        #[arg(long)]
        preview: bool,
    },
    List,
    /// Show or set a skill's state: off, user, name-only, user-only or always.
    State(SkillStateArgs),
    Search {
        query: String,
    },
    Help {
        skill: String,
    },
    Execute {
        skill: String,
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
    },
}

/// Show or set a skill's state: off, user, name-only, user-only or always.
#[derive(Debug, Parser)]
#[command(name = "/skills state")]
pub struct SkillStateArgs {
    pub skill: Option<String>,
    pub state: Option<String>,
    /// Read or change only this mode (ID or name). Global off takes precedence.
    #[arg(long)]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SendModeArg {
    /// Deliver after the current tool step (or immediately if idle).
    Steer,
    /// Queue for the next turn after the current turn finishes.
    #[value(name = "next-turn")]
    NextTurn,
}

#[derive(Debug, Subcommand)]
pub enum SessionCommands {
    /// Inspect the live local coordination registry without starting a session.
    Live {
        #[arg(long)]
        json: bool,
    },
    /// Stop an idle persistent worker without opening its session.
    ShutdownWorker {
        id: String,
    },
    /// Request cancellation of one task owned by this saved session.
    StopTask {
        id: String,
        task_id: String,
    },
    /// Restore trust for one saved session; explicitly list every project root.
    Trust {
        id: String,
        #[arg(long = "folder", required = true)]
        folders: Vec<PathBuf>,
    },
    ImportLegacy {
        source: PathBuf,
        #[arg(long)]
        preview: bool,
    },
    List,
    Show {
        id: String,
    },
    /// Export a consistent JSONL backup of a saved session.
    Export {
        id: String,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Restore only missing App Server state from a matching export. Pending work stays paused.
    RestoreAppServer {
        id: String,
        file: PathBuf,
    },
    /// Summarize a saved conversation while preserving its original transcript.
    Compact {
        id: String,
        #[arg(long, default_value = "")]
        instructions: String,
    },
    /// Queue a user message into a saved session (steers a running turn or wakes an idle host).
    Send {
        id: String,
        message: String,
        /// Delivery mode: steer (default) or next-turn.
        #[arg(long, value_enum, default_value_t = SendModeArg::Steer)]
        mode: SendModeArg,
    },
}

#[derive(Debug, Subcommand)]
pub enum PluginCommands {
    ImportLegacy {
        source: String,
        #[arg(long)]
        preview: bool,
    },
    List,
    Install {
        source: String,
    },
    Update {
        id: String,
        source: String,
    },
    Enable {
        id: String,
    },
    Disable {
        id: String,
    },
    Search {
        query: String,
        #[arg(long, env = "CLAUDE_PLUGIN_REGISTRY")]
        registry: String,
    },
    Remove {
        id: String,
    },
    /// Execute with the current user's permissions in the selected project.
    Run {
        id: String,
        command: String,
        #[arg(long, default_value = "null")]
        input: String,
        #[arg(long)]
        yes: bool,
    },
}

#[cfg(test)]
mod tests {
    #[test]
    fn voice_config_distinguishes_an_omitted_model_from_an_explicit_switch() {
        use clap::Parser;
        for model in [None, Some("tinyasr"), Some("whisper"), Some("qwen3-asr"), Some("qwen3-asr-1.7b")] {
            let mut args = vec!["dcl", "voice-config", "local", "--language", "zh"];
            if let Some(name) = model {
                args.extend(["--model", name]);
            }
            let cli = super::Cli::try_parse_from(args).unwrap();
            let Some(super::Commands::VoiceConfig {
                model: parsed,
                language,
                ..
            }) = cli.command
            else {
                panic!("expected voice-config");
            };
            assert_eq!(parsed.as_deref(), model);
            assert_eq!(language.as_deref(), Some("zh"));
        }
    }

    #[test]
    fn alias_help_explains_the_interactive_command_and_optional_classifier() {
        use clap::Parser;
        let help = super::Cli::try_parse_from(["dcl", "alias", "--help"]).unwrap_err().to_string();
        assert!(help.contains("/alias") && help.contains("optional classifier"), "{help}");
        assert_eq!(super::Cli::try_parse_from(["dcl", "alias"]).unwrap().prompt.as_deref(), Some("alias"));
    }

    #[test]
    fn role_is_optional_validated_and_defaults_to_no_override() {
        use clap::Parser;
        assert!(super::Cli::try_parse_from(["dcl"]).unwrap().role.is_none());
        assert!(matches!(
            super::Cli::try_parse_from(["dcl", "--role", "router"])
                .unwrap()
                .role,
            Some(super::RoleArg::Router)
        ));
        assert!(matches!(
            super::Cli::try_parse_from(["dcl", "--resume", "id", "--role", "agent"])
                .unwrap()
                .role,
            Some(super::RoleArg::Agent)
        ));
        assert!(matches!(
            super::Cli::try_parse_from(["dcl", "--role", "supervisor"])
                .unwrap()
                .role,
            Some(super::RoleArg::Supervisor)
        ));
        for role in ["operator", "tester", "coder", "reviewer"] {
            assert!(super::Cli::try_parse_from(["dcl", "--role", role]).is_err());
        }
    }

    #[test]
    fn request_help_describes_both_recorded_transports() {
        use clap::Parser;
        for args in [vec!["dcl", "--help"], vec!["dcl", "requests", "--help"]] {
            let help = super::Cli::try_parse_from(args).unwrap_err().to_string();
            assert!(help.contains("HTTP") && help.contains("logical WebSocket"), "{help}");
        }
    }

    #[test]
    fn yolo_is_full_access_and_keeps_explicit_worker_modes() {
        let mut cli = super::Cli::try_parse_with_mode_source(["dcl", "--yolo"]).unwrap();
        cli.normalize();
        assert!(cli.full_access && cli.allow_dangerously_skip_permissions);
        assert!(matches!(
            cli.permission_mode,
            super::PermissionModeArg::Bypass
        ));
        let mut worker =
            super::Cli::try_parse_with_mode_source(["dcl", "--yolo", "--permission-mode", "plan"])
                .unwrap();
        worker.normalize();
        assert!(worker.full_access);
        assert!(matches!(
            worker.permission_mode,
            super::PermissionModeArg::Plan
        ));
    }
    #[test]
    fn config_help_includes_peripheral_keys() {
        use clap::Parser;
        let help = super::Cli::try_parse_from(["dcl", "config", "set", "--help"]).unwrap_err().to_string();
        for key in ["shell.toolDefault", "python.path", "knowledge.enabled", "experience.enabled",
                    "memory.", "model_tips.", "superAgent.agents.", "summarize_long_command_output", "no_subprocess"] {
            assert!(help.contains(key), "{key}: {help}");
        }
    }

    #[test]
    fn permission_mode_tracks_explicit_ask_without_confusing_default() {
        let default = super::Cli::try_parse_with_mode_source(["dcl"]).unwrap();
        assert!(matches!(default.permission_mode, super::PermissionModeArg::Auto));
        assert!(!default.permission_mode_explicit);
        assert!(
            super::Cli::try_parse_with_mode_source(["dcl", "--permission-mode", "ask"])
                .unwrap()
                .permission_mode_explicit
        );
    }
    use super::*;
    #[test]
    fn skill_help_lists_all_five_states() {
        use clap::Parser;
        let help = super::Cli::try_parse_from(["dcl", "skills", "state", "--help"]).unwrap_err().to_string();
        let (_, slash) = deepseek_code_core::cli_commands::COMMANDS.iter().find(|(cmd, _)| *cmd == "/skills").unwrap();
        assert!(help.contains("--mode") && slash.contains("--mode"));
        for state in ["off", "user", "name-only", "user-only", "always"] {
            assert!(help.split("Usage:").next().unwrap().contains(state) && slash.contains(state), "{help} {slash}");
        }
    }

    #[test]
    fn original_permission_flags_are_explicit_and_unambiguous() {
        let mut cli = Cli::try_parse_from(["dcl", "--dangerously-skip-permissions"]).unwrap();
        cli.normalize();
        assert!(matches!(cli.permission_mode, PermissionModeArg::Bypass));
        assert!(Cli::try_parse_from([
            "dcl",
            "--dangerously-skip-permissions",
            "--permission-mode",
            "plan"
        ])
        .is_err());
        assert!(matches!(
            Cli::try_parse_from(["dcl", "--permission-mode", "acceptEdits"])
                .unwrap()
                .permission_mode,
            PermissionModeArg::AcceptEdits
        ));
        assert!(matches!(
            Cli::try_parse_from(["dcl", "--permission-mode", "bypassPermissions"])
                .unwrap()
                .permission_mode,
            PermissionModeArg::Bypass
        ));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("append.md");
        std::fs::write(&path, "UTF-8 中文").unwrap();
        let cli = Cli::try_parse_from([
            "dcl",
            "--system-prompt",
            "Base",
            "--append-system-prompt-file",
            path.to_str().unwrap(),
        ])
        .unwrap();
        assert_eq!(cli.system_prompt_text().unwrap(), "Base\n\nUTF-8 中文");
    }
    #[test]
    fn sdk_input_and_turn_budget_preserve_short_print_prompt() {
        let cli = Cli::try_parse_from([
            "dcl",
            "-p",
            "initial",
            "--input-format",
            "stream-json",
            "--max-requests",
            "2",
            "--max-turns",
            "3",
        ])
        .unwrap();
        assert_eq!(cli.prompt.as_deref(), Some("initial"));
        assert!(cli.print_short);
        assert_eq!(cli.input_format, InputFormat::StreamJson);
        assert_eq!((cli.max_requests, cli.max_turns), (Some(2), Some(3)));
        assert!(Cli::try_parse_from(["dcl", "--max-turns", "0"]).is_err());
        assert!(Cli::try_parse_from(["dcl", "--max-requests", "0"]).is_err());
        assert!(Cli::try_parse_from(["dcl", "--input-format", "invalid"]).is_err());
    }

    #[test]
    fn prompt_sources_compose_and_reject_ambiguous_input() {
        let cli = Cli::try_parse_from([
            "dcl",
            "--system-prompt",
            "Base",
            "--append-system-prompt",
            "Extra",
        ])
        .unwrap();
        assert_eq!(cli.system_prompt_text().unwrap(), "Base\n\nExtra");
        assert!(Cli::try_parse_from([
            "dcl",
            "--system-prompt",
            "Base",
            "--system-prompt-file",
            "prompt.txt",
        ])
        .is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prompt.txt");
        std::fs::write(&path, "中文 instructions").unwrap();
        let cli = Cli::try_parse_from([
            "dcl",
            "--system-prompt-file",
            path.to_str().unwrap(),
            "--append-system-prompt",
            "Extra",
        ])
        .unwrap();
        assert_eq!(
            cli.system_prompt_text().unwrap(),
            "中文 instructions\n\nExtra"
        );
        std::fs::write(&path, [0xff]).unwrap();
        assert!(cli.system_prompt_text().is_err());
        std::fs::remove_file(path).unwrap();
        assert!(cli.system_prompt_text().is_err());
    }

    #[test]
    fn continuation_is_exclusive_with_explicit_resume_and_auto_route() {
        assert!(Cli::try_parse_from(["dcl", "-c"]).unwrap().continue_session);
        assert!(Cli::try_parse_from(["dcl", "-c", "--resume", "id"]).is_err());
        assert!(Cli::try_parse_from(["dcl", "-c", "--auto-route"]).is_err());
    }

    #[test]
    fn root_short_flags_do_not_shadow_subcommand_flags() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
        assert!(
            Cli::try_parse_from(["dcl", "-p", "hello"])
                .unwrap()
                .print_short
        );
        assert!(
            matches!(Cli::try_parse_from(["dcl", "query", "-p", "hello"]).unwrap().command,
            Some(Commands::Query { prompt: Some(value) }) if value == "hello")
        );
        assert!(matches!(
            Cli::try_parse_from(["dcl", "stress-test", "-c", "2"])
                .unwrap()
                .command,
            Some(Commands::StressTest { concurrency: 2, .. })
        ));
    }
    #[test]
    fn remote_launcher_accepts_listen_and_optional_token_prompt() {
        let mut cli = Cli::try_parse_with_mode_source([
            "dcl",
            "--rc",
            "listen",
            "--dangerously-skip-permissions",
        ])
        .unwrap();
        cli.normalize();
        assert!(matches!(
            cli.command,
            Some(Commands::RemoteControl {
                action: RemoteControlCommands::Listen { port: 30086, .. }
            })
        ));
        assert!(matches!(cli.permission_mode, PermissionModeArg::Bypass));
        let cli = Cli::try_parse_with_mode_source([
            "dcl",
            "--rc",
            "connect",
            "192.168.1.20:30086",
            "--token",
        ])
        .unwrap();
        assert!(
            matches!(cli.command, Some(Commands::RemoteControl { action: RemoteControlCommands::Connect { token: Some(token), .. } }) if token.is_empty())
        );
    }
}

#[derive(Debug, Subcommand)]
pub enum FileMemoryCommands {
    /// Preview catalog pointer repairs; pass the returned token to apply that exact preview.
    Repair {
        #[arg(long)]
        confirm: Option<String>,
    },
    List {
        query: Option<String>,
    },
    /// Store a UTF-8 Markdown file; omit version only when creating a new entry.
    Put {
        name: String,
        source: PathBuf,
        #[arg(long)]
        version: Option<String>,
    },
    Delete {
        name: String,
        #[arg(long)]
        version: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum CuaCommands {
    /// Run the native Rust Computer Use stdio MCP server (for Codex node_repl and external MCP hosts).
    Mcp,
    /// Check OS Computer Use permissions and guide the user through granting Accessibility and Screen Recording.
    Setup {
        /// Check status and open Settings without waiting for permissions to be granted.
        #[arg(long)]
        no_wait: bool,
    },
    /// Manage the standalone Aqua-session Helper App (`DeepSeek Computer Use.app`) Unix socket daemon.
    Helper {
        #[command(subcommand)]
        action: CuaHelperCommands,
    },
    /// Invoke a single Computer Use tool and print its JSON result.
    Call {
        /// Tool name (e.g. list_apps, list_windows, get_app_state, click, set_value).
        tool: String,
        /// Optional JSON object of tool arguments.
        #[arg(long)]
        args: Option<String>,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum CuaHelperCommands {
    /// Install & sign `~/Applications/DeepSeek Computer Use.app` and start its Aqua LaunchAgent (macOS).
    Install {
        /// Exact local code-signing identity name or certificate SHA-1. Required for stable upgrades.
        #[arg(long, value_name = "IDENTITY")]
        signing_identity: Option<String>,
    },
    /// Run the Unix domain socket Computer Use helper daemon in the foreground.
    Serve {
        /// Optional Unix socket path override (defaults to `$DEEPSEEK_CODE_DATA_DIR/state/cua-helper.sock`).
        #[arg(long)]
        socket: Option<String>,
    },
    /// Check whether the Computer Use Helper App daemon is running and reachable.
    Status,
    /// Check the installed Aqua Helper and recover its service if needed. Print one JSON report.
    #[cfg(target_os = "macos")]
    Ensure,
    /// Stop and unload the Computer Use Helper App LaunchAgent (macOS).
    Stop,
}
