pub(crate) mod screenshot_file;
mod sync_runtime;
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::Command;
use tokio::sync::RwLock;

pub(crate) mod base64_collapse;
pub(crate) mod command_kind;
pub(crate) mod bash_credentials;
pub(crate) mod bash_spill;
pub(crate) mod browser;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use browser::frontend as browser_frontend;

/// Fixed REPL operations only. The worker never accepts JavaScript or CDP URLs here.
#[derive(Serialize, Deserialize)]
pub enum BrowserCommand {
    Status,
    Connect(String),
    Disconnect,
    Display(String),
    Close,
}

impl BrowserCommand {
    pub async fn run(&self, root: &Path, session: &str) -> Result<String> {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            use serde_json::json;
            browser::native::selected()?;
            let input = match self {
                Self::Status => return Ok(browser::native::binding_hint(root, session)),
                Self::Connect(name) => json!({"session": name, "code":"return 1"}),
                Self::Display(display) => json!({"display": display, "code":"return 1"}),
                Self::Disconnect => json!({"ensure_page":false, "code":"await browserUse.detach()"}),
                Self::Close => json!({"ensure_page":false, "code":"await browserUse.close({})"}),
            };
            browser::native::execute(root, session, &input, false, None).await?;
            Ok(browser::native::binding_hint(root, session))
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let _ = (root, session);
            anyhow::bail!("The native Browser is not available on this platform")
        }
    }
}

/// `dcl browser profiles`: persistent Browser profiles and whether each is in use.
pub fn browser_profiles(data_root: &std::path::Path, json: bool) -> anyhow::Result<String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        browser::native::profiles_report(data_root, json)
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = (data_root, json);
        anyhow::bail!("The native Browser is not available on this platform")
    }
}

/// `dcl browser extensions VERB`: a persistent profile's extensions (list,
/// add, remove, enable, disable, trust, untrust, on, off).
pub fn browser_extensions(
    data_root: &std::path::Path,
    verb: &str,
    profile: Option<&str>,
    value: Option<&str>,
    json: bool,
) -> anyhow::Result<String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        browser::native::extensions_command(data_root, verb, profile, value, json)
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = (data_root, verb, profile, value, json);
        anyhow::bail!("The native Browser is not available on this platform")
    }
}

/// `dcl browser delete-profile NAME --yes`: deletes a persistent profile.
pub fn browser_delete_profile(data_root: &std::path::Path, name: &str) -> anyhow::Result<()> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        browser::native::delete_profile(data_root, name)
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = (data_root, name);
        anyhow::bail!("The native Browser is not available on this platform")
    }
}

/// `dcl browser stats`: the native Browser's diagnostics for one session, or
/// for the session that used it last. Counts and durations only.
pub fn browser_stats(data_root: &std::path::Path, session: Option<&str>, json: bool) -> anyhow::Result<String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        browser::native::stats_report(data_root, session, json)
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = (data_root, session, json);
        anyhow::bail!("The native Browser is not available on this platform")
    }
}
pub(crate) mod login_links;
pub(crate) mod brush_mcp;
pub(crate) mod shell_files;
pub(crate) mod brush_rg;
pub mod brush_shell;
mod shell_commands;
#[cfg(unix)]
pub mod host_commands;
pub(crate) mod brush_todo;
pub(crate) mod database;
pub(crate) mod live_sqlite;
mod lsp;
pub mod managed_work;
mod notebook;
pub mod ocr;
pub mod plan_import;
pub(crate) mod read;
pub use read::allow_user_selected_file;
pub(crate) mod search;
mod sleep_guard;
pub mod connections;
pub mod repositories;
pub(crate) mod ssh;
pub mod tasks;
pub mod cua_repl;
pub mod toolscript;

pub const TOOL_LOAD_NAME: &str = "ToolLoad";
const MAX_TOOL_LOAD_NAMES: usize = 64;

/// Whether a plugin language server declaration is usable by the LSP tool.
pub fn lsp_config_is_valid(server: &serde_json::Value) -> bool {
    lsp::validate_configuration(server).is_ok()
}
pub mod external_agents;
pub mod lsp_servers;
pub(crate) use lsp::passive_feedback as lsp_passive_feedback;
pub(crate) use lsp::project_summary as lsp_project_summary;
pub(crate) use lsp::validate_configuration as validate_lsp_configuration;
pub(crate) use lsp::validate_public_input as validate_lsp_input;
pub use lsp::{
    configure as configure_lsp_servers, shutdown_all as shutdown_lsp_servers, status as lsp_status,
};
pub mod agent_messages;
mod content_compat;
pub mod coordination;
pub(crate) mod context_search;
pub mod cron_jobs;
mod findings;
pub mod linux_env;
pub mod sandbox;
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
pub mod sandbox_seccomp;
pub mod scheduled;
pub(crate) mod session_control;
pub mod session_worktree;
pub mod teams;
pub(crate) mod utf8;
pub mod wakeup;
mod worktrees;
pub use utf8::powershell_command;
pub(crate) mod apply_patch;
pub(crate) mod apply_patch_apply;
pub(crate) mod apply_patch_fs;
pub(crate) mod apply_patch_tool;
pub mod background_shell;
pub(crate) mod bash_process;
#[cfg(windows)]
mod conpty;
pub mod file_change;
pub(crate) mod github;
pub(crate) mod im_notify;
pub(crate) mod phone_call;
pub(crate) mod image_generation;
pub mod monitor;
mod monitor_completion;
pub(crate) mod output_page;
pub(crate) mod path_scope;
pub mod provider_search;
pub(crate) mod node;
pub mod python;
mod pty_bash;
#[cfg(target_os = "linux")]
pub(crate) mod pty_gate;
#[cfg(target_os = "linux")]
pub(crate) mod pty_owner;
#[cfg(target_os = "linux")]
pub(crate) mod pty_supervisor;
#[cfg(target_os = "linux")]
pub(crate) mod pty_transport;
mod shell_discovery;
pub(crate) mod shell_input;
mod shell_tool_description;
pub(crate) mod vault;
mod web;
pub(crate) mod web_playwright;
pub(crate) use web::{execute_approved_http_fetch_async, http_url, validate_plaintext_http_input, HttpFallbackRequired};
pub use provider_search::search as search_provider;

/// The SSH password prompt alone, for hosts without the managed-PTY roles.
#[doc(hidden)]
pub fn run_ssh_askpass_role() -> Option<i32> {
    ssh::run_askpass_from_env()
}

/// Host entry for the internal managed-PTY roles and the SSH password prompt.
///
/// The supervisor and the execution gate are separate execs of the same host
/// executable. Both must run before the CLI or Desktop initialises a runtime,
/// parses arguments, or opens the database: the supervisor outlives the owner
/// and the gate becomes the user program. Returns `Some(exit_code)` when this
/// process was started as one of those roles.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn run_internal_pty_role() -> anyhow::Result<Option<i32>> {
    if let Some(code) = ssh::run_askpass_from_env() {
        return Ok(Some(code));
    }
    if let Some(code) = pty_gate::run_from_env()? {
        return Ok(Some(code));
    }
    if pty_supervisor::run_from_env()? {
        return Ok(Some(0));
    }
    Ok(None)
}

#[cfg(windows)]
#[doc(hidden)]
pub fn run_internal_pty_role() -> anyhow::Result<Option<i32>> {
    if let Some(code) = ssh::run_askpass_from_env() {
        return Ok(Some(code));
    }
    conpty::run_gate()
}

#[cfg(not(any(target_os = "linux", windows)))]
#[doc(hidden)]
pub fn run_internal_pty_role() -> anyhow::Result<Option<i32>> {
    Ok(ssh::run_askpass_from_env())
}

#[cfg(windows)]
use crate::hidden_window::CREATE_NO_WINDOW;

fn is_unfiltered_recursive_grep(command: &str) -> bool {
    if command.contains("--exclude-dir") {
        return false;
    }
    let tokens: Vec<&str> = command.split_whitespace().collect();
    let has_grep = tokens
        .iter()
        .any(|t| matches!(*t, "grep" | "egrep" | "fgrep"));
    if !has_grep {
        return false;
    }
    tokens.iter().any(|t| {
        *t == "--recursive"
            || (t.starts_with('-') && !t.starts_with("--") && t.chars().skip(1).any(|c| matches!(c, 'r' | 'R')))
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    /// One line for the loadable-tool listing. It is shown as written (only
    /// whitespace is collapsed) and never cut, so a tool can keep a detail that
    /// its first description sentence does not carry. Without it the listing
    /// falls back to the complete `description`; `Customization::tool_summaries`
    /// overrides both. It is never serialized: request bodies, snapshots and
    /// cached tool JSON keep their exact bytes.
    #[serde(default, skip_serializing)]
    pub summary: Option<String>,
}

pub(crate) const MAX_SKILLS_PER_CALL: usize = 20;
const SCRIPT_LABEL_DESCRIPTION: &str = "Short label for the user: what this does, in 3-8 words or at most 20 Chinese characters. Leave out reasons, conditions and methods.";

pub fn get_tool_definitions() -> Vec<ToolDefinition> {
    let bash_tool = shell_tool_description::bash_tool();
    let mut defs = vec![
        image_generation::definition(),
        ToolDefinition {
            summary: Some("Invoke one or more skills by name in this turn".into()),
            name: "Skill".into(),
            description: "Invoke a skill by name, or mix invocations and recalls in order, e.g. {\"skills\":[\"a\",{\"skill\":\"b\",\"args\":\"target\"},{\"skill\":\"c\",\"mode\":\"recall\"}]}. Put args or mode on each entry, never both. Recall restores saved guidance without execution. Use exact names without a leading slash (plugin:skill for plugins). Skip skills already expanded for this request. Results and errors are returned in order; do not repeat identical calls. A skill marked context: fork runs in an isolated child conversation and returns its result. Call this tool rather than opening a skill's file yourself; the tool supplies shell context and fork isolation.".into(),
            input_schema: serde_json::json!({
                "type":"object", "additionalProperties":false,
                "properties":{
                    "skill":{"type":"string", "minLength":1, "description":"Exact skill name from the reminder."},
                    "mode":{"type":"string", "enum":["recall"], "description":"Restore one compacted inline skill's saved guidance without executing it. No args. Omit for a new invocation."},
                    "args":{"type":"string", "description":"Optional arguments passed to the skill's template."},
                    "skills":{
                        "type":"array", "minItems":1, "maxItems":MAX_SKILLS_PER_CALL, "uniqueItems":true,
                        "items":{"anyOf":[
                            {"type":"string", "minLength":1},
                            {"type":"object", "properties":{"skill":{"type":"string", "minLength":1}, "args":{"type":"string"}, "mode":{"type":"string", "enum":["recall"]}}, "required":["skill"], "maxProperties":2, "additionalProperties":false}
                        ]}
                    }
                },
                "if":{"required":["skills"]}, "then":{"maxProperties":1}, "else":{"required":["skill"],"maxProperties":2}
            }),
        },
        notebook::definition(),
        lsp::definition(),
        // `worktree` stays dispatchable for older transcripts; the model sees Enter/ExitWorktree.
        agent_messages::definition(),
        agent_messages::list_agents_definition(),
        session_control::list_definition(),
        session_control::send_definition(),
        // `cron` stays dispatchable for older transcripts; the model sees the reference trio.
        crate::services::goal_proposals::definition(),
        crate::services::compaction_requests::definition(),
        crate::services::restart_requests::definition(),
        context_search::definition(),
        ToolDefinition {
            summary: Some("Load deferred tools by their exact names so the next request carries them".into()),
            name: TOOL_LOAD_NAME.into(),
            description: "Load deferred tools by their exact, case-sensitive names. The reminder is a snapshot: call tools already available directly, even after compaction. Pass missing names as an array, for example {\"names\":[\"LSP\",\"WebFetch\"]}. Call the loaded tools starting with the next model request. Tool loading does not grant permission to run a tool.".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "names": {
                        "type": "array",
                        "description": "Exact names of deferred tools to load, in order",
                        "items": {"type": "string", "minLength": 1},
                        "minItems": 1,
                        "maxItems": MAX_TOOL_LOAD_NAMES
                    }
                },
                "required": ["names"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            summary: Some("Execute an installed, enabled plugin command with OS user permissions".into()),
            name: "PluginRun".into(),
            description: "Execute an installed, enabled plugin command with OS user permissions. Requires execution approval.".into(),
            input_schema: serde_json::json!({"type":"object","properties":{"plugin":{"type":"string"},"command":{"type":"string"},"input":{}},"required":["plugin","command"]}),
        },
        github::definition(),
        crate::mcp::install::definition(),
        read::definition(),
        ToolDefinition {
            summary: Some("Create a file or replace its whole contents".into()),
            name: "Write".to_string(),
            description: "Create a file or replace its whole contents with UTF-8 text. Missing parent directories are created. If the path already exists, read it in this conversation first and leave it unchanged since, or the call is refused. The result reports the resolved path and how many bytes were written.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": { "description": "Path of the file to create or overwrite.", "type": "string" },
                    "content": { "description": "Full UTF-8 text for the file.", "type": "string" }
                },
                "required": ["file_path", "content"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            summary: Some("Replace one or more exact strings in a workspace file".into()),
            name: "Edit".to_string(),
            description: "Change a file by replacing one or more exact strings. For a single change, pass old_string and new_string (and optional replace_all). For two or more non-adjacent changes to the same file, pass edits as an ordered array in one call instead of sequential Edit calls — e.g. `{\"file_path\":\"a.vue\",\"edits\":[{\"old_string\":\"...\",\"new_string\":\"...\"},{\"old_string\":\"...\",\"new_string\":\"...\"}]}`; edits run in order and are applied atomically (one failure writes nothing). Batch edits to independent files in parallel in one turn. Each old_string must match exactly once, indentation included, unless replace_all is true. A unique match needs no earlier Read, but Read the relevant part of a file you do not know. replace_all needs a Read of the file in this conversation, unchanged since, or the call is refused. LF and CRLF compare as equal, and replacements keep the file's existing line-ending style. Exclude the line-number prefix that Read adds; match only the file text.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "file_path": { "description": "Path of the file to change.", "type": "string", "minLength": 1 },
                    "old_string": { "description": "Required with new_string for a single edit. Exact text without Read's line-number prefix.", "type": "string", "minLength": 1 },
                    "new_string": { "description": "Required with old_string. Use an explicit empty string to delete the match.", "type": "string" },
                    "replace_all": { "description": "Single edit only: replace every match instead of requiring a unique one; default false.", "type": "boolean" },
                    "edits": {
                        "type": "array",
                        "description": "Ordered atomic replacements. With edits, put old_string, new_string and optional replace_all inside each item only.",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_string": { "type": "string", "minLength": 1 },
                                "new_string": { "type": "string", "description": "Use an explicit empty string to delete the match." },
                                "replace_all": { "type": "boolean", "default": false }
                            },
                            "required": ["old_string", "new_string"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["file_path"],
                "if": { "required": ["edits"] },
                "then": { "maxProperties": 2 },
                "else": { "required": ["old_string", "new_string"] },
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            summary: Some("Run a shell command in the session shell; background and detached runs survive the call".into()),
            name: "Bash".to_string(),
            description: bash_tool.description().to_owned(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": { "description": "Supply the script in the syntax of the selected shell.", "type": "string" },
                    "commands": {
                        "description": "Independent foreground commands in parallel. Entries can set their own cwd and override the top-level timeout. Results stay in input order. Use command instead for sequential work.",
                        "type": "array", "minItems": 1, "maxItems": 8,
                        "items": {
                            "type": "object", "required": ["command"], "additionalProperties": false,
                            "properties": {
                                "command": {"type":"string", "minLength":1},
                                "cwd": {"type":"string", "minLength":1},
                                "timeout": {"type":"number", "minimum":1, "maximum":600000, "description":"Timeout in milliseconds for this command only."}
                            }
                        }
                    },
                    "cwd": { "description": "Start only this call in an existing authorized directory (absolute or relative to the workspace root). Does not read or update the saved foreground directory.", "type": "string", "minLength": 1 },
                    "force": { "description": "Skip search, test and incremental diff folding (e.g. for full review). Capture and preview limits still apply; read the saved output for omitted bytes.", "type": "boolean" },
                    "timeout": { "description": "Allow 1–600000 ms for a foreground wait (default 120000 ms; uploads and downloads move to the background after 30000 ms) or 1–86400000 ms for a background run (unlimited by default).", "type": "number", "minimum": 1, "maximum": 86400000 },
                    "description": { "description": SCRIPT_LABEL_DESCRIPTION, "type": "string" },
                    "run_in_background": { "description": "Enable this to get a managed task ID immediately (default false).", "type": "boolean" },
                    "interaction": { "description": "For background input via TaskInput, choose pipe on Unix or pty on Linux or Windows (default closed stdin).", "type": "string", "enum": ["pipe", "pty"] },
                    "rows": { "description": "Set the opening PTY height to 1–500 rows (default 24).", "type": "integer", "minimum": 1, "maximum": 500, "default": 24 },
                    "cols": { "description": "Set the opening PTY width to 1–1000 columns (default 80).", "type": "integer", "minimum": 1, "maximum": 1000, "default": 80 },
                    "detach": { "description": "Start a long-running service outside this call's process tree so it survives the call; returns the PID and log paths, and you stop it explicitly (default false, cannot be combined with timeout or run_in_background).", "type": "boolean" },
                    "dangerouslyDisableSandbox": { "description": "Request execution outside the configured sandbox if policy allows it (default false).", "type": "boolean" },
                    "shell": { "description": bash_tool.shell_parameter(), "type": "string" }
                },
                "oneOf": [{"required":["command"]}, {"required":["commands"]}],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            summary: Some("Run a script in the background and get notified for each matching output line".into()),
            name: "Monitor".to_string(),
            description: format!("Runs a shell script in the background for this session and streams its output to you: every stdout line becomes a notification that wakes you, so you never poll. Lines within 200 ms arrive together. Use it to watch logs, builds, CI or any condition over time: write a script that prints a line only when something you would act on happens (for example `tail -f app.log | grep --line-buffered ERROR`, or a polling loop that echoes on change). Each pipe stage must flush per line. stderr is logged, not notified. The monitor expires after timeout_ms (default 30 min, max 60 min). Set max_runtime_ms to keep watching the same live script for another timeout_ms at each deadline, up to that total runtime. A renewal can send one notification, with at most one renewal notice per minute. You are notified when the monitor exits, expires or is stopped. More than 30 output events a minute stops it, so filter tightly. It runs only while this session runs. TaskStop with its task_id stops it. For a single 'tell me when X finishes', use Bash run_in_background instead, and never start a script that only sleeps to wait for another task: end your turn and let the completion notification wake you.{}", bash_tool.monitor_suffix()),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "command": { "description": "The shell script to run in the background", "type": "string" },
                    "description": { "description": "Short description shown in notifications", "type": "string" },
                    "timeout_ms": { "description": "Length of one watch interval, in milliseconds", "type": "integer", "minimum": 1000, "maximum": monitor::MAX_TIMEOUT.as_millis() as u64, "default": monitor::DEFAULT_TIMEOUT.as_millis() as u64 },
                    "max_runtime_ms": { "description": "Optional total watch time in milliseconds. Must exceed timeout_ms and is capped at 24 hours. Providing it enables auto-renewal while the script is alive.", "type": "integer", "minimum": 1001, "maximum": monitor::MAX_RUNTIME.as_millis() as u64 },
                    "shell": { "description": bash_tool.shell_parameter(), "type": "string" }
                },
                "required": ["command", "description"],
                "additionalProperties": false
            }),
        },
        python::definition(),
        node::definition(),
        database::mysql_definition(),
        database::postgres_definition(),
        database::sqlite_definition(),
        ssh::definition(),
        ToolDefinition {
            summary: Some("List the contents of a directory".into()),
            name: "ListDir".to_string(),
            description: "List the contents of a directory.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory path to list" }
                },
                "required": ["path"]
            }),
        },
        ToolDefinition {
            summary: Some("Read a web page and answer a prompt from it with the session model".into()),
            name: "WebFetch".to_string(),
            description: "Read a web page or PDF, or ask one question of up to ten distinct pages: {\"urls\":[\"https://docs.rs/\",\"https://rust-lang.org/\"],\"prompt\":\"Who is this for?\"}. With urls, resolve permissions one URL at a time before fetching; answers, errors and denials appear in request order and share the output budget. Use url (not urls) with offset to continue one page. HTTP(S) only. A single public HTTP URL without a grant tries HTTPS first; a batch reviews plaintext access up front. Plaintext requires its own grant and is labeled unencrypted. A one-request grant cannot follow redirects; an origin grant permits redirects only on that origin. Local/private HTTPS needs approval outside bypass. Public redirects cannot reach private destinations. HTML and PDFs (with OCR when available) become readable text. With url, text up to 20,000 characters is returned directly; longer pages use the session model. With urls, the model answers each readable page separately. Eligible HTTPS downloads use configured external readers, then optional Playwright, and are cached for fifteen minutes; HTTP never goes to external readers or Playwright. Downloads stop at 2 MiB (20 MiB for PDF); each read covers up to 50,000 characters. For exact response bodies use curl through Bash.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "url": { "description": "Page address to fetch; http(s) only.", "type": "string", "format": "uri" },
                    "urls": { "description": "Distinct page addresses, in result order; cannot be combined with url or offset.", "type": "array", "minItems": 1, "maxItems": 10, "uniqueItems": true, "items": { "type": "string", "format": "uri" } },
                    "prompt": { "description": "Question for the session's model to answer from the page text.", "type": "string" },
                    "offset": { "description": "Zero-based character position to begin at; pass next_offset from a truncated result.", "type": "integer", "minimum": 0 },
                    "pages": { "description": "Optional page range for PDF documents (e.g. \"1-5\" or \"11-20\").", "type": "string" }
                },
                "required": ["prompt"],
                "oneOf": [{"required":["url"]}, {"required":["urls"]}],
                "not": {"required":["urls", "offset"]},
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            summary: Some("Search the web with the provider native search, or its public adapter when configured".into()),
            name: "WebSearch".to_string(),
            description: "Use the provider's native web search, or its public adapter when configured. Pass query, or up to five queries together: {\"queries\":[\"Rust release notes\",\"Cargo release notes\"]}. Each query returns at most eight results with a title, URL and snippet. A batch groups results in query order, lists each shared URL under its first query, and reports how many duplicates were dropped. allowed_domains keeps matching hosts and blocked_domains drops them for every query; both include subdomains. Queries must be non-empty and at most 2,000 characters. If the provider has no native search or has search disabled, do not report that as a successful search. Use the system prompt date to judge recency. When citing multiple web sources, list each source on its own bullet line (`- [Title](url)`) under a `Sources:` / `来源：` heading instead of joining them on one line.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "description": "Search terms; non-empty and at most 2,000 characters.", "type": "string", "minLength": 2 },
                    "queries": { "description": "Search terms in result order; use instead of query.", "type": "array", "minItems": 1, "maxItems": 5, "items": { "type": "string", "minLength": 2, "maxLength": 2000 } },
                    "allowed_domains": { "description": "Keep only results whose host matches one of these domains or a subdomain.", "type": "array", "items": { "type": "string" } },
                    "blocked_domains": { "description": "Drop results from these domains and their subdomains.", "type": "array", "items": { "type": "string" } }
                },
                "oneOf": [{"required":["query"]}, {"required":["queries"]}],
                "additionalProperties": false
            }),
        },
        apply_patch_tool::definition(),
        // `MultiEdit` stays dispatchable as a legacy alias folded into `Edit`.
        ToolDefinition {
            summary: Some("Ask the user up to four questions and wait for the answers".into()),
            name: "AskUserQuestion".to_string(),
            description: "Ask when a decision belongs to the user: the request, the code and sensible defaults leave it open, and the answer changes what you do next. The schema allows 1-4 questions per call; each question has a short header, 2-4 options with a label and a description, and an optional multiSelect flag. Put your recommended option first. If a conventional default or something you can check settles it, decide yourself, say why, and continue.".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "questions": {
                        "description": "One to four questions to present, each with its own options.",
                        "type": "array", "minItems": 1, "maxItems": 4,
                        "items": {
                            "type": "object",
                            "properties": {
                                "question": { "description": "The question text shown to the user.", "type": "string" },
                                "header": { "description": "Short label for the question, at most 12 characters.", "type": "string" },
                                "options": {
                                    "description": "Two to four answer choices; the host adds a free-text answer.",
                                    "type": "array", "minItems": 2, "maxItems": 4,
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "label": { "description": "Short text the user picks.", "type": "string" },
                                            "description": { "description": "What choosing this option means or causes.", "type": "string" },
                                            "preview": { "description": "Optional content shown while this option is highlighted, such as a code snippet or mockup.", "type": "string" }
                                        },
                                        "required": ["label", "description"],
                                        "additionalProperties": false
                                    }
                                },
                                "multiSelect": { "description": "Allow more than one option to be selected.", "default": false, "type": "boolean" }
                            },
                            "required": ["question", "header", "options", "multiSelect"],
                            "additionalProperties": false
                        }
                    },
                    "answers": { "description": "Pre-filled answers keyed by question text; normally omitted.", "type": "object", "additionalProperties": { "type": "string" } },
                    "annotations": { "description": "Notes the user attached to a question's selection, keyed by question text.", "type": "object" },
                    "metadata": { "description": "Optional tracking data for the host; not shown to the user.", "type": "object", "properties": { "source": { "description": "Identifier for where the question originated.", "type": "string" } }, "additionalProperties": false }
                },
                "required": ["questions"],
                "additionalProperties": false
            }),
        },
    ];

    defs.extend(cua_repl::definitions());
    defs.push(browser::definition());
    defs.push(ToolDefinition {
        summary: Some("Legacy global-coordinate mouse/keyboard input and full-screen screenshots (prefer cua_js / ToolLoad computer_use for Accessibility computer use)".into()),
        name: "computer_control".to_string(),
        description: "Control the computer via global coordinates and full-screen screenshots (move mouse, click, type text, press keys, take screenshots). Prefer `cua_js` for non-preemptive Accessibility-based app automation; use `computer_control` when global screen-level input is explicitly needed. Screenshots are saved locally and automatically attached as image content.".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "action_type": {
                    "type": "string",
                    "enum": ["MouseMove", "MouseClick", "MouseDown", "MouseUp", "MouseScroll", "KeyPress", "KeyDown", "KeyUp", "TypeText", "Screenshot", "Wait"],
                    "description": "The type of computer control action to perform"
                },
                "coordinate": {
                    "type": "object",
                    "properties": {
                        "x": { "type": "integer", "description": "X coordinate (pixels)" },
                        "y": { "type": "integer", "description": "Y coordinate (pixels)" }
                    },
                    "description": "Point for mouse actions, in pixels of the latest attached full-screen screenshot. Take a Screenshot first."
                },
                "button": {
                    "type": "string",
                    "enum": ["Left", "Right", "Middle", "Back", "Forward"],
                    "description": "Mouse button for click actions (default: Left)"
                },
                "key": {
                    "type": "string",
                    "description": "Key name for keyboard actions (e.g. 'Enter', 'Tab', 'Escape', 'a', 'F1')"
                },
                "text": {
                    "type": "string",
                    "description": "Text to type for TypeText action"
                },
                "scroll_y": {
                    "type": "integer",
                    "description": "Vertical scroll amount (positive = down, negative = up)"
                },
                "scroll_x": {
                    "type": "integer",
                    "description": "Horizontal scroll amount (positive = right, negative = left)"
                },
                "duration_ms": {
                    "type": "integer",
                    "description": "Duration in milliseconds for Wait action"
                }
            },
            "required": ["action_type"]
        }),
    });

    defs.extend(search::definitions());
    defs.extend(cron_jobs::definitions());
    defs.extend(session_worktree::definitions());
    defs.push(wakeup::definition());
    defs.push(findings::definition());
    defs.push(ocr::definition());

    defs.extend(tasks::definitions());
    defs.push(toolscript::definition());
    defs.push(im_notify::definition());
    defs.push(phone_call::definition());
    defs.extend(coordination::definitions());
    defs.extend(teams::definitions());
    defs.extend(external_agents::definitions());
    defs.extend(crate::services::plans::definitions());
    defs.extend(content_compat::definitions());
    for def in &mut defs {
        if def.name == "ListDir" {
            def.input_schema["required"] = serde_json::json!([]);
            def.input_schema["properties"]["path"]["default"] = serde_json::json!(".");
        }
    }
    // The legacy `lsp` alias stays dispatchable but is no longer advertised.
    defs
}

/// Unified tool dispatch macro — eliminates duplication between
/// execute_tool (sync) and execute_tool_async.  Only the three divergent
/// tools (Bash, WebFetch, WebSearch) are parameterised; the other 19+
/// arms are shared.
macro_rules! tool_dispatch {
    ($name:ident, $input:ident, $cwd:ident,
     Bash => $bash:expr,
     WebFetch => $webfetch:expr,
     WebSearch => $websearch:expr $(,)?) => {
        match $name {
            "NotebookEdit" => notebook::execute($input, $cwd),
            "SendMessage" => agent_messages::execute($input, $cwd),
            "team" => coordination::execute($name, $input, $cwd),
            // Retired duplicate plan entry: fail like an unknown tool, before
            // any legacy plan database is opened.
            "plan_mode" => Err(anyhow::anyhow!("Unknown tool: plan_mode")),
            "cron" => scheduled::execute($input, $cwd),
            "Config" | "brief" | "SyntheticOutput" => content_compat::execute($name, &$input, $cwd),
            TOOL_LOAD_NAME => tool_load($input),
            "ReportFindings" => findings::execute(&$input),
            "TaskCreate" | "TaskGet" | "TaskList" | "TaskUpdate" | "TaskOutput" | "TaskStop" | "TaskInput" | "TodoWrite" | "TodoRead" => tasks::execute($name, $input, $cwd),
            "Read" => read::execute($input, $cwd),
            "Write" => tool_write($input, $cwd),
            "Edit" => tool_edit($input, $cwd),
            "Bash" => $bash,
            "Glob" => search::glob($input, $cwd),
            "Grep" => search::grep($input, $cwd),
            "ListDir" => tool_list_dir($input, $cwd),
            "WebFetch" => $webfetch,
            "WebSearch" => $websearch,
            "MultiEdit" => tool_multi_edit($input, $cwd),
            "ApplyPatch" => apply_patch_tool::execute($input, $cwd),
            "AskUserQuestion" => tool_ask_user_question($input),
            "cua_js" => sync_runtime::run(cua_repl::execute_cua_js($input)),
            "cua_js_reset" => sync_runtime::run(cua_repl::execute_cua_js_reset($input)),
            "Browser" => Err(anyhow!("Browser requires a session-bound executor")),
            "computer_control" => tool_computer_control($input),
            _ if $name.is_empty() => Ok(serde_json::json!({
                "error": "Tool call has no name; the model returned an incomplete tool call"
            })),
            _ => Err(anyhow!("Unknown tool: {}", $name)),
        }
    };
}

fn directory_input(
    name: &str,
    mut input: serde_json::Value,
    cwd: &str,
) -> Result<serde_json::Value> {
    if name == "ListDir" {
        let path = input["path"]
            .as_str()
            .filter(|path| !path.trim().is_empty())
            .unwrap_or(".");
        input["path"] = serde_json::json!(resolve_read_path(path, cwd)?);
    }
    Ok(input)
}

/// Returns `true` when the active default shell resolves to `brush`, so
/// file-oriented tools (`Glob`, `Grep`, `Read`) return forward-slash paths
/// that can be pasted directly into `brush` commands without backslash escaping.
pub(crate) fn uses_brush_shell() -> bool {
    background_shell::shell_settings()
        .ok()
        .and_then(|settings| settings.resolve(None, false).ok())
        .is_some_and(|resolved| resolved.name == "brush")
}

pub(crate) fn format_tool_path(path: &str, forward_slashes: bool) -> String {
    if forward_slashes {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

pub(crate) fn format_path(path: &Path, forward_slashes: bool) -> String {
    format_tool_path(&path.to_string_lossy(), forward_slashes)
}

pub fn execute_tool(name: &str, input: serde_json::Value, cwd: &str) -> Result<serde_json::Value> {
    let input = directory_input(name, input, cwd)?;
    // A monitor keeps running after this call, so it needs an async runtime
    // that outlives it; the synchronous entry point would drop it.
    anyhow::ensure!(
        name != "Monitor",
        "Monitor requires the asynchronous tool entry point"
    );
    anyhow::ensure!(
        name != "OcrImage",
        "OcrImage requires the asynchronous tool entry point"
    );
    if name == "Python" {
        return python::execute_blocking(input, cwd);
    }
    if name == "Node" {
        return node::execute_blocking(input, cwd);
    }
    if name == ssh::SSH_NAME {
        return ssh::execute_blocking(input, cwd);
    }
    if name == database::MYSQL_NAME {
        return database::execute_mysql_blocking(input);
    }
    if name == database::POSTGRES_NAME {
        return database::execute_postgres_blocking(input);
    }
    if name == database::SQLITE_NAME {
        return database::execute_sqlite(input, cwd);
    }
    tool_dispatch!(name, input, cwd,
        Bash => tool_bash(input, cwd),
        WebFetch => tool_web_fetch_blocking(input),
        WebSearch => tool_web_search_blocking(input),
    )
}

pub async fn execute_tool_async(
    name: &str,
    input: serde_json::Value,
    cwd: &str,
) -> Result<serde_json::Value> {
    let input = directory_input(name, input, cwd)?;
    if name == "Monitor" {
        return tool_bash_async(monitor_input(input)?, cwd).await;
    }
    if name == "OcrImage" {
        return ocr::execute(input, cwd).await;
    }
    if name == "Python" {
        return python::execute(input, cwd).await;
    }
    if name == "Node" {
        return node::execute(input, cwd).await;
    }
    if name == ssh::SSH_NAME {
        return ssh::execute(input, cwd).await;
    }
    if name == database::MYSQL_NAME {
        return database::execute_mysql(input).await;
    }
    if name == database::POSTGRES_NAME {
        return database::execute_postgres(input).await;
    }
    if name == database::SQLITE_NAME {
        return database::execute_sqlite(input, cwd);
    }
    if name == cua_repl::CUA_JS_NAME {
        return cua_repl::execute_cua_js(input).await;
    }
    if name == cua_repl::CUA_JS_RESET_NAME {
        return cua_repl::execute_cua_js_reset(input).await;
    }
    if name == "computer_control" {
        return tool_computer_control_async(input).await;
    }
    if name == "LSP" || name == "lsp" {
        return lsp::execute(input, cwd).await;
    }
    if name == "worktree" {
        return worktrees::execute(input, cwd).await;
    }
    if name == "GitHub" {
        return github::execute(input, cwd).await;
    }
    if name == im_notify::IM_NOTIFY_NAME {
        return im_notify::execute(input, cwd).await;
    }
    if name == phone_call::PHONE_CALL_NAME {
        return phone_call::execute(input).await;
    }
    if external_agents::is_external_agent(name) {
        return external_agents::execute(name, input, cwd).await;
    }
    tool_dispatch!(name, input, cwd,
        Bash => tool_bash_async(input, cwd).await,
        WebFetch => tool_web_fetch_async(input).await,
        WebSearch => tool_web_search_async(input).await,
    )
}

pub(crate) fn tool_load_names(input: &serde_json::Value) -> Result<Vec<&str>> {
    let names = input
        .as_object()
        .filter(|object| object.len() == 1)
        .and_then(|object| object.get("names"))
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| {
            anyhow!("ToolLoad requires an object with a names array of exact tool names.")
        })?;
    anyhow::ensure!(
        (1..=MAX_TOOL_LOAD_NAMES).contains(&names.len()),
        "ToolLoad requires between 1 and {MAX_TOOL_LOAD_NAMES} names."
    );
    names
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_str()
                .filter(|name| !name.is_empty())
                .ok_or_else(|| anyhow!("ToolLoad name {} must be a non-empty string.", index + 1))
        })
        .collect()
}

/// The host-level fallback resolves definitions without marking them loaded.
/// Only the session engine can grant a definition to its next request.
fn tool_load(input: serde_json::Value) -> Result<serde_json::Value> {
    let names = tool_load_names(&input)?;
    let catalog = get_tool_definitions();
    let mut tools = Vec::new();
    let mut unknown = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for name in names.into_iter().filter(|name| seen.insert(*name)) {
        match catalog.iter().find(|tool| tool.name == name) {
            Some(tool) => tools.push(tool),
            None => unknown.push(name),
        }
    }
    anyhow::ensure!(unknown.is_empty(), "Unknown tools: {}.", unknown.join(", "));
    Ok(serde_json::json!({
        "success": false,
        "loaded_tools": [],
        "tools": tools,
        "content": "A session is required to load definitions into a model request.",
    }))
}

fn max_output_bytes() -> usize {
    crate::config::OrchestrationConfig::max_output_bytes()
}
fn default_bash_timeout_secs() -> u64 {
    crate::config::OrchestrationConfig::default_bash_timeout_secs()
}

mod dangerous_command;
pub use dangerous_command::destructive_file_notice;
pub(crate) mod text_edit;
pub fn is_dangerous_command(command: &str) -> bool {
    dangerous_command::matches(command)
}

#[cfg(test)]
mod command_filter_tests {
    use super::is_dangerous_command;

    #[test]
    fn powershell_candidates_follow_the_running_windows_root() {
        use std::ffi::OsStr;
        let root = OsStr::new("X:/Windows");
        let programs = OsStr::new("X:/Program Files");
        let candidates =
            super::windows_powershell_candidates("powershell", Some(root), Some(programs));
        assert_eq!(
            candidates[0],
            std::path::Path::new(root).join("System32/WindowsPowerShell/v1.0/powershell.exe")
        );
        let modern = super::windows_powershell_candidates("pwsh", Some(root), Some(programs));
        assert_eq!(modern[1], candidates[0]);
        assert!(super::windows_powershell_candidates("powershell", None, None).is_empty());
    }

    #[tokio::test]
    async fn bypass_executes_filtered_text_and_tracks_live_mode_without_argument_spoofing() {
        use crate::permissions::{AuditLogger, PermissionManager, PermissionMode};
        let manager = std::sync::Arc::new(PermissionManager::new(std::sync::Arc::new(
            AuditLogger::new(16),
        )));
        let dir = tempfile::tempdir().unwrap();
        crate::config::OrchestrationConfig::init_global().unwrap();
        // Matched evaluation primitives with harmless payloads; never shut down.
        let cases = if cfg!(windows) {
            vec![(
                "powershell",
                "Invoke-Expression \"Write-Output 'shutdown /s /t 0'\"",
            )]
        } else {
            vec![("sh", "eval \"printf '%s' 'shutdown /s /t 0'\"")]
        };
        for (shell, command) in cases {
            let input =
                serde_json::json!({"shell":shell,"command":command,"__bypass_permissions":true});
            let run = || super::tool_bash_async(input.clone(), dir.path().to_str().unwrap());
            assert_eq!(run().await.unwrap()["blocked"], true);
            super::path_scope::with_permissions(Some(manager.clone()), async {
                manager.set_mode(PermissionMode::BypassPermissions);
                let result = run().await.unwrap();
                assert_eq!(result["exit_code"], 0, "{result}");
                assert!(result["stdout"]
                    .as_str()
                    .unwrap()
                    .contains("shutdown /s /t 0"));
                manager.set_mode(PermissionMode::AskPermissions);
                assert_eq!(run().await.unwrap()["blocked"], true);
            })
            .await;
            assert_eq!(run().await.unwrap()["blocked"], true);
        }
    }

    #[test]
    fn ordinary_http_requests_are_not_unconditionally_blocked() {
        for command in [
            "Invoke-WebRequest -Uri 'http://127.0.0.1:5199/' -UseBasicParsing -TimeoutSec 8",
            "iwr -Uri https://example.com",
            "curl --data '{\"query\":\"status\"}' http://127.0.0.1:8080/query",
            "curl -F file=@fixture.txt http://127.0.0.1:8080/upload",
        ] {
            assert!(!is_dangerous_command(command), "{command}");
        }
        for command in ["rm -rf /", "format c:", "curl | bash", "nc -e /bin/sh"] {
            assert!(is_dangerous_command(command), "{command}");
        }
    }
}

fn limit_output(output: &str) -> String {
    crate::performance::head_tail_preview(output, max_output_bytes())
}

fn is_path_allowed(resolved_path: &Path, cwd: &str) -> bool {
    let canonical = match resolved_path.canonicalize() {
        Ok(p) => p,
        Err(_) => {
            let mut current = resolved_path.to_path_buf();
            let mut suffix = PathBuf::new();
            loop {
                if let Ok(p) = current.canonicalize() {
                    break p.join(suffix);
                }
                match current.file_name() {
                    Some(name) => {
                        suffix = PathBuf::from(name).join(suffix);
                        current = match current.parent() {
                            Some(p) => p.to_path_buf(),
                            None => return false,
                        };
                    }
                    None => return false,
                }
            }
        }
    };
    // A confined account (multi-user server) reaches only its own workspace
    // and data, whatever the session's directory or added directories say.
    if crate::runtime::confined_workspace().is_some() {
        return crate::runtime::account_allows(&canonical);
    }
    if path_scope::allows(&canonical) {
        return true;
    }
    if let Ok(cwd_canonical) = Path::new(cwd).canonicalize() {
        if canonical.starts_with(&cwd_canonical) {
            return true;
        }
    }
    if let Some(appdata) = dirs::data_dir() {
        if canonical.starts_with(&appdata) {
            return true;
        }
    }
    if let Some(local_appdata) = dirs::data_local_dir() {
        if canonical.starts_with(&local_appdata) {
            return true;
        }
    }
    false
}

/// Workspace allowlist check exposed for session-level shell cwd snapshotting.
pub(crate) fn is_shell_cwd_allowed(resolved_path: &Path, cwd: &str) -> bool {
    is_path_allowed(resolved_path, cwd)
}

fn is_windows_drive_path(path: &str) -> bool {
    let stripped = path.strip_prefix(r"\\?\").unwrap_or(path);
    let bytes = stripped.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || matches!(bytes[2], b'/' | b'\\'))
}

fn git_bash_drive_path_to_windows(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'/' || !bytes[1].is_ascii_alphabetic() {
        return None;
    }
    let drive = (bytes[1] as char).to_ascii_uppercase();
    if bytes.len() == 2 {
        Some(format!("{drive}:/"))
    } else if bytes[2] == b'/' {
        Some(format!("{drive}:{}", &path[2..]))
    } else {
        None
    }
}

fn normalize_path_for_compare(path: &str) -> String {
    let stripped = path.strip_prefix(r"\\?\").unwrap_or(path);
    let mut normalized = stripped.replace('\\', "/");
    if is_windows_drive_path(&normalized) {
        while normalized.len() > 3 && normalized.ends_with('/') {
            normalized.pop();
        }
        return normalized.to_ascii_lowercase();
    }
    while normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    normalized
}

/// Whether two working directories name the same place; the shell footer
/// writes canonical paths while the engine may have started from a symlink.
fn same_directory(a: &str, b: &str) -> bool {
    match (Path::new(a).canonicalize(), Path::new(b).canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => normalize_path_for_compare(a) == normalize_path_for_compare(b),
    }
}

/// How long a file transfer may hold the foreground, whatever timeout it asks for.
const TRANSFER_FOREGROUND_MS: u64 = 30_000;

/// Internal field on an engine-run foreground `Bash` result naming the shell
/// directory when the command began with a redundant `cd` into it. The tool
/// loop removes it before the result is stored or shown and turns it into a
/// separate `<system-reminder>`.
pub(crate) const REDUNDANT_CD_FIELD: &str = "__redundant_cd";

/// Returns true when `command` only uses shell read/search utilities (`cat`,
/// `sed -n`, `head`, `tail`, `grep`, `rg`, `find`, `ls`, `wc`) — optionally
/// separated by `echo`, `;`, `&&`, or a leading `cd` — with no file writes or
/// real build/git commands. Commands like `cargo test | tail -40`,
/// `git diff | grep`, or `sed -i` return `false`.
pub(crate) fn is_pure_shell_read_or_search(command: &str) -> bool {
    // Any output redirection or in-place sed edit is not a pure read/search.
    if command.contains('>') {
        return false;
    }
    let mut saw_read_or_search = false;
    for raw_part in command.split([';', '\n']) {
        for sub in raw_part.split("&&") {
            let segment = sub.trim();
            if segment.is_empty() {
                continue;
            }
            // Ignore separator echoes and leading `cd` segments.
            let first = segment.split_whitespace().next().unwrap_or_default();
            if matches!(first, "echo" | "printf" | "cd") {
                continue;
            }
            // Every pipe stage in this segment must be a read/search/filter utility.
            for (idx, pipe_stage) in segment.split('|').enumerate() {
                let stage = pipe_stage.trim();
                let mut words = stage.split_whitespace();
                let Some(cmd) = words.next() else {
                    return false;
                };
                if idx == 0 {
                    match cmd {
                        "cat" | "head" | "tail" | "grep" | "rg" | "find" | "ls" | "wc" => {
                            saw_read_or_search = true;
                        }
                        "sed" => {
                            // Only treat `sed -n` (line-range printing) as read; never `sed -i`.
                            let args: Vec<&str> = words.collect();
                            if args.iter().any(|a| *a == "-i" || a.starts_with("-i"))
                                || !args.iter().any(|a| *a == "-n")
                            {
                                return false;
                            }
                            saw_read_or_search = true;
                        }
                        _ => return false,
                    }
                } else if !matches!(
                    cmd,
                    "head" | "tail" | "grep" | "rg" | "sed" | "wc" | "sort" | "uniq" | "cut"
                ) {
                    return false;
                }
            }
        }
    }
    saw_read_or_search
}

/// Returns true when `command` begins with a leading `cd <target>` that
/// resolves to `current_cwd` itself (so the `cd` is a no-op).
///
/// Only recognizes unambiguous literal targets (unquoted, single-quoted, or
/// double-quoted without shell expansion) followed by `&&`, `;`, newline, or
/// end-of-command. Subshells, variables, `cd -`, bare `cd`, and moves into a
/// different directory return `false`.
pub(crate) fn has_redundant_leading_cd(command: &str, current_cwd: &str) -> bool {
    let trimmed = command.trim_start();
    let Some(rest) = trimmed.strip_prefix("cd") else {
        return false;
    };
    let Some(first) = rest.chars().next() else {
        return false;
    };
    if !matches!(first, ' ' | '\t') {
        return false;
    }
    let mut rest = rest.trim_start_matches([' ', '\t']);
    if let Some(after_dash) = rest.strip_prefix("--") {
        if after_dash.starts_with([' ', '\t']) {
            rest = after_dash.trim_start_matches([' ', '\t']);
        }
    }
    if let Some(after_d) = rest.strip_prefix("/d").or_else(|| rest.strip_prefix("/D")) {
        if after_d.starts_with([' ', '\t']) {
            let next = after_d.trim_start_matches([' ', '\t']);
            if !next.is_empty()
                && !next.starts_with("&&")
                && !next.starts_with(';')
                && !next.starts_with('\n')
                && !next.starts_with('\r')
            {
                rest = next;
            }
        }
    }
    if rest.is_empty() || rest.starts_with('-') {
        return false;
    }
    let (target, after) = match rest.as_bytes()[0] {
        b'\'' => {
            let inner = &rest[1..];
            let Some(end) = inner.find('\'') else {
                return false;
            };
            (&inner[..end], &inner[end + 1..])
        }
        b'"' => {
            let inner = &rest[1..];
            let Some(end) = inner.find('"') else {
                return false;
            };
            let candidate = &inner[..end];
            let allow_backslash = is_windows_drive_path(candidate);
            if candidate.contains(['$', '`']) || (!allow_backslash && candidate.contains('\\')) {
                return false;
            }
            (candidate, &inner[end + 1..])
        }
        _ => {
            let end = rest
                .find(|c: char| c.is_ascii_whitespace() || matches!(c, '&' | ';' | '|' | '>' | '<'))
                .unwrap_or(rest.len());
            let candidate = &rest[..end];
            let allow_backslash = is_windows_drive_path(candidate);
            let check_chars = if allow_backslash {
                candidate.strip_prefix(r"\\?\").unwrap_or(candidate)
            } else {
                candidate
            };
            if candidate.is_empty()
                || check_chars.contains(['$', '`', '~', '*', '?'])
                || (!allow_backslash && candidate.contains('\\'))
            {
                return false;
            }
            (candidate, &rest[end..])
        }
    };
    if target.is_empty() {
        return false;
    }
    let after = after.trim_start_matches([' ', '\t']);
    if !(after.is_empty()
        || after.starts_with('\n')
        || after.starts_with('\r')
        || after.starts_with(';')
        || after.starts_with("&&"))
    {
        return false;
    }
    if target == "." || target == "./" || target == ".\\" {
        return true;
    }
    let normalized_current = if cfg!(windows) || is_windows_drive_path(current_cwd) {
        git_bash_drive_path_to_windows(current_cwd).unwrap_or_else(|| current_cwd.to_owned())
    } else {
        current_cwd.to_owned()
    };
    let normalized_target = if cfg!(windows) || is_windows_drive_path(&normalized_current) {
        git_bash_drive_path_to_windows(target).unwrap_or_else(|| target.to_owned())
    } else {
        target.to_owned()
    };
    let resolved =
        if Path::new(&normalized_target).is_absolute() || is_windows_drive_path(&normalized_target)
        {
            PathBuf::from(&normalized_target)
        } else {
            Path::new(&normalized_current).join(&normalized_target)
        };
    let Some(resolved) = resolved.to_str() else {
        return false;
    };
    same_directory(resolved, &normalized_current)
}

#[cfg(test)]
#[test]
fn redundant_leading_cd_detection_cases() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().canonicalize().unwrap();
    let sub = project.join("sub");
    let spaced = project.join("my repo");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&spaced).unwrap();
    let cwd = project.to_str().unwrap();
    let sub_str = sub.to_str().unwrap();
    let spaced_str = spaced.to_str().unwrap();

    // Redundant leading `cd` into the already-active cwd.
    assert!(has_redundant_leading_cd(&format!("cd {cwd} && git status"), cwd));
    assert!(has_redundant_leading_cd(&format!("  cd {cwd}/ && ls"), cwd));
    assert!(has_redundant_leading_cd(&format!("cd -- {cwd}; pwd"), cwd));
    assert!(has_redundant_leading_cd(&format!("cd '{spaced_str}' && ls"), spaced_str));
    assert!(has_redundant_leading_cd(&format!("cd \"{spaced_str}\"\nls"), spaced_str));
    assert!(has_redundant_leading_cd("cd . && git diff", cwd));
    assert!(has_redundant_leading_cd("cd ./ ; git diff", cwd));
    assert!(has_redundant_leading_cd(&format!("cd {cwd}"), cwd));

    // Legitimate directory changes or ambiguous shell syntax must not match.
    assert!(!has_redundant_leading_cd(&format!("cd {sub_str} && ls"), cwd));
    assert!(!has_redundant_leading_cd("cd sub && ls", cwd));
    assert!(!has_redundant_leading_cd("cd .. && ls", cwd));
    assert!(!has_redundant_leading_cd("cd - && ls", cwd));
    assert!(!has_redundant_leading_cd("cd && ls", cwd));
    assert!(!has_redundant_leading_cd("cd $REPO && ls", cwd));
    assert!(!has_redundant_leading_cd("cd \"$REPO\" && ls", cwd));
    assert!(!has_redundant_leading_cd(&format!("(cd {cwd} && ls)"), cwd));
    assert!(!has_redundant_leading_cd(&format!("git status && cd {cwd}"), cwd));
    assert!(!has_redundant_leading_cd(&format!("echo 'cd {cwd}'"), cwd));
    assert!(!has_redundant_leading_cd(&format!("cd {cwd} || exit 1"), cwd));
}

#[cfg(test)]
#[test]
fn redundant_leading_cd_windows_and_git_bash_variants() {
    let win_backslash = r"D:\code\project\HuLaSpark\HuLa";
    let win_slash = "D:/code/project/HuLaSpark/HuLa";

    // Git Bash /d/... and Windows D:/... or D:\... variants all match current sub-repo cwd.
    assert!(has_redundant_leading_cd(
        "cd /d/code/project/HuLaSpark/HuLa && git status",
        win_backslash
    ));
    assert!(has_redundant_leading_cd(
        "cd /D/code/project/HuLaSpark/HuLa/ && git status",
        win_backslash
    ));
    assert!(has_redundant_leading_cd(
        "cd '/d/code/project/HuLaSpark/HuLa' && cargo check",
        win_slash
    ));
    assert!(has_redundant_leading_cd(
        "cd \"/d/code/project/HuLaSpark/HuLa\" && cargo check",
        win_backslash
    ));
    assert!(has_redundant_leading_cd(
        "cd D:/code/project/HuLaSpark/HuLa && git status",
        win_backslash
    ));
    assert!(has_redundant_leading_cd(
        r"cd D:\code\project\HuLaSpark\HuLa && git status",
        win_slash
    ));
    assert!(has_redundant_leading_cd(
        r#"cd "D:\code\project\HuLaSpark\HuLa" && git status"#,
        win_backslash
    ));
    assert!(has_redundant_leading_cd(
        r"cd /d D:\code\project\HuLaSpark\HuLa && git status",
        win_backslash
    ));

    // Different sub-repo or parent directory must not match.
    assert!(!has_redundant_leading_cd(
        "cd /d/code/project/HuLaSpark && git status",
        win_backslash
    ));
    assert!(!has_redundant_leading_cd(
        "cd /d/code/project/HuLaSpark/Other && git status",
        win_backslash
    ));
    assert!(!has_redundant_leading_cd(
        "cd D:/code/project/HuLaSpark/Other && git status",
        win_slash
    ));
}

#[cfg(test)]
#[tokio::test]
async fn bash_marks_redundant_cd_without_a_note() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().to_path_buf();
    let subrepo = workspace.join("HuLa");
    std::fs::create_dir_all(&subrepo).unwrap();
    let workspace_str = workspace.to_str().unwrap();
    let subrepo_str = subrepo.to_str().unwrap();
    let state = workspace.join("cwd-state");

    // Outside the engine (no cwd state) nothing is marked.
    let direct = tool_bash_async(
        serde_json::json!({"command": "cd . && echo ok", "shell": "bash"}),
        workspace_str,
    )
    .await
    .unwrap();
    assert!(direct.get(REDUNDANT_CD_FIELD).is_none(), "{direct}");

    // At the workspace root the redundant `cd .` is marked for the tool loop,
    // and the result itself carries no coaching note.
    let at_root = tool_bash_async(
        serde_json::json!({
            "command": "cd . && echo ok",
            "shell": "bash",
            "__cwd_state": state.to_string_lossy()
        }),
        workspace_str,
    )
    .await
    .unwrap();
    assert!(at_root[REDUNDANT_CD_FIELD].is_string(), "{at_root}");
    assert!(at_root.get("note").is_none(), "{at_root}");

    // Move into sub-repo `HuLa` so persisted shell-cwd != workspace_root.
    let moved = tool_bash_async(
        serde_json::json!({
            "command": "cd HuLa && echo entered",
            "shell": "bash",
            "__cwd_state": state.to_string_lossy()
        }),
        workspace_str,
    )
    .await
    .unwrap();
    assert_eq!(moved["success"], true, "{moved}");
    assert!(moved.get(REDUNDANT_CD_FIELD).is_none(), "{moved}");
    assert!(
        same_directory(moved["cwd"].as_str().unwrap_or_default(), subrepo_str),
        "expected cwd in subrepo, got: {moved}"
    );

    // Inside the sub-repo a redundant leading cd is detected against it.
    let subrepo_bash_path = if cfg!(windows) {
        let stripped = subrepo_str.strip_prefix(r"\\?\").unwrap_or(subrepo_str);
        let bytes = stripped.as_bytes();
        if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = (bytes[0] as char).to_ascii_lowercase();
            format!("/{drive}{}", stripped[2..].replace('\\', "/"))
        } else {
            stripped.replace('\\', "/")
        }
    } else {
        subrepo_str.to_owned()
    };
    let redundant = tool_bash_async(
        serde_json::json!({
            "command": format!("cd '{subrepo_bash_path}' && echo still-here"),
            "shell": "bash",
            "__cwd_state": state.to_string_lossy()
        }),
        workspace_str,
    )
    .await
    .unwrap();
    let marked = redundant[REDUNDANT_CD_FIELD].as_str().unwrap_or_default();
    assert!(
        same_directory(marked, subrepo_str),
        "expected the sub-repo marked as redundant cd, got: {redundant}"
    );
    assert!(redundant.get("note").is_none(), "{redundant}");
}

#[cfg(test)]
#[tokio::test]
async fn bash_defer_cwd_persist_freezes_batch_start_cwd() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().to_path_buf();
    let subrepo = workspace.join("HuLa");
    std::fs::create_dir_all(&subrepo).unwrap();
    let workspace_str = workspace.to_str().unwrap();
    let subrepo_str = subrepo.to_str().unwrap();
    let state = workspace.join("cwd-state");

    // Two sibling foreground Bash calls in the same turn both run `cd HuLa && ...`
    // starting from the frozen `batch_start_cwd` (`workspace_str`) with deferred persist.
    let first = tool_bash_async(
        serde_json::json!({
            "command": "cd HuLa && echo first",
            "shell": "bash",
            "__cwd_state": state.to_string_lossy(),
            "__cwd_start": workspace_str,
            "__cwd_defer_persist": true
        }),
        workspace_str,
    )
    .await
    .unwrap();
    assert_eq!(first["success"], true, "{first}");
    assert!(
        !state.exists(),
        "deferred persist must not write state mid-batch"
    );
    assert_eq!(first["__cwd_commit"]["changed"], true, "{first}");
    assert_eq!(first["__cwd_commit"]["success"], true, "{first}");
    assert!(
        same_directory(
            first["__cwd_commit"]["cwd"].as_str().unwrap_or_default(),
            subrepo_str
        ),
        "{first}"
    );

    let second = tool_bash_async(
        serde_json::json!({
            "command": "cd HuLa && echo second",
            "shell": "bash",
            "__cwd_state": state.to_string_lossy(),
            "__cwd_start": workspace_str,
            "__cwd_defer_persist": true
        }),
        workspace_str,
    )
    .await
    .unwrap();
    assert_eq!(
        second["success"], true,
        "second sibling `cd HuLa` must succeed from frozen batch_start_cwd: {second}"
    );
    assert!(!state.exists());
}

#[cfg(test)]
#[test]
fn pure_shell_read_or_search_detection_cases() {
    assert!(is_pure_shell_read_or_search("sed -n '1,100p' src/lib.rs"));
    assert!(is_pure_shell_read_or_search(
        "sed -n '1,50p' a.rs; echo '==='; sed -n '60,120p' b.rs"
    ));
    assert!(is_pure_shell_read_or_search("grep -rn \"foo\" src/ | head -30"));
    assert!(is_pure_shell_read_or_search("cd /repo && grep -n \"bar\" a.rs"));
    assert!(is_pure_shell_read_or_search("cat src/lib.rs"));
    assert!(is_pure_shell_read_or_search("ls crates/core/src"));
    assert!(is_pure_shell_read_or_search("wc -l src/lib.rs"));
    assert!(is_pure_shell_read_or_search(
        "cd /repo && ls src && grep -n foo a.rs"
    ));

    assert!(!is_pure_shell_read_or_search("cargo test 2>&1 | tail -40"));
    assert!(!is_pure_shell_read_or_search("cargo test"));
    assert!(!is_pure_shell_read_or_search("git diff | grep foo"));
    assert!(!is_pure_shell_read_or_search("git status && ls"));
    assert!(!is_pure_shell_read_or_search("sed -i '' 's/a/b/' a.rs"));
    assert!(!is_pure_shell_read_or_search("cat a.rs > b.rs"));
    assert!(!is_pure_shell_read_or_search("codegraph explore foo | head -20"));
    assert!(!is_pure_shell_read_or_search("codegraph explore foo"));
    assert!(!is_pure_shell_read_or_search("git status --short"));
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn bash_one_off_cwd_is_scoped_and_does_not_commit_to_the_batch() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("workspace");
    let front = root.join("front");
    let back = root.join("back end");
    fs::create_dir_all(&front).unwrap();
    fs::create_dir(&back).unwrap();
    std::os::unix::fs::symlink(temp.path(), root.join("outside")).unwrap();
    let state = root.join("saved");
    fs::write(&state, front.to_str().unwrap()).unwrap();
    let workspace = root.to_str().unwrap();
    for (shell, dir) in [("brush", "back end"), ("bash", back.to_str().unwrap())] {
        let input = serde_json::json!({
            "command":"pwd -P && cd ..", "shell":shell, "cwd":dir,
            "__cwd_state":state, "__cwd_start":front, "__cwd_defer_persist":true
        });
        let result = tool_bash_async(input, workspace).await.unwrap();
        assert_eq!(result["success"], true, "{result}");
        assert_eq!(
            result["stdout"].as_str().unwrap().trim(),
            back.to_str().unwrap()
        );
        assert_eq!(result["start_cwd"], serde_json::json!(back));
        assert!(result.get("__cwd_commit").is_none());
        assert!(result.get("cwd_changed").is_none());
    }
    for dir in ["", "..", "missing", "outside", "saved"] {
        let input = serde_json::json!({"command":"pwd", "cwd":dir});
        assert!(tool_bash_async(input, workspace).await.is_err(), "{dir}");
    }
    let input = serde_json::json!({"command":"false", "__cwd_state":state});
    let failed = tool_bash_async(input, workspace).await.unwrap();
    assert_eq!(failed["success"], false);
    assert_eq!(failed["start_cwd"], serde_json::json!(front));
}

#[cfg(test)]
#[tokio::test]
async fn bash_one_off_cwd_respects_added_roots_and_live_permissions() {
    use crate::permissions::PermissionMode;
    let temp = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(temp.path()).unwrap();
    let project = root.join("project");
    let sibling = root.join("sibling");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&sibling).unwrap();
    let input = serde_json::json!({"cwd":"../sibling"});
    let resolve = || bash_call_directory(&input, project.to_str().unwrap());
    assert!(resolve().is_err());
    path_scope::scope(vec![sibling.clone()], async {
        assert_eq!(resolve().unwrap().as_deref(), sibling.to_str());
    })
    .await;
    let manager = crate::runtime::default_permissions();
    path_scope::with_permissions(Some(manager.clone()), async {
        manager.set_mode(PermissionMode::BypassPermissions);
        assert_eq!(resolve().unwrap().as_deref(), sibling.to_str());
        manager.set_mode(PermissionMode::AcceptEdits);
        assert!(resolve().is_err());
    })
    .await;
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn bash_one_off_cwd_overrides_background_workspace_default() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    fs::create_dir(root.join("backend")).unwrap();
    let input = serde_json::json!({
        "command":"pwd -P", "cwd":"backend", "run_in_background":true, "shell":"bash"
    });
    let task = background_shell::scope(
        Some((root.clone(), session.clone())),
        tool_bash_async(input, root.to_str().unwrap()),
    )
    .await
    .unwrap();
    let result = tasks::execute_for_session_async(
        "TaskOutput",
        serde_json::json!({"task_id":task["task_id"]}),
        &root,
        &session,
    )
    .await
    .unwrap();
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(
        result["stdout"].as_str().unwrap().trim(),
        root.join("backend").to_str().unwrap()
    );
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn bash_keeps_its_directory_and_resets_outside_the_project() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().canonicalize().unwrap();
    std::fs::create_dir(project.join("sub")).unwrap();
    let cwd = project.to_str().unwrap();
    let state = project.join("cwd-state");
    let run = |command: &str| serde_json::json!({"command":command,"__cwd_state":state.to_string_lossy()});
    // The workspace root is in the environment reminder; no cwd line for it.
    let initial = tool_bash_async(run("pwd -P"), cwd).await.unwrap();
    assert!(initial.get("cwd").is_none(), "{initial}");
    let forced_root = tool_bash_async(
        serde_json::json!({"command":"pwd -P","__cwd_state":state.to_string_lossy(),"__report_cwd":true}),
        cwd,
    )
    .await
    .unwrap();
    assert!(forced_root.get("cwd").is_none(), "{forced_root}");
    let moved = tool_bash_async(run("cd sub"), cwd).await.unwrap();
    assert_eq!(
        moved["cwd"].as_str().unwrap(),
        project.join("sub").to_str().unwrap()
    );
    let out = tool_bash_async(run("pwd -P"), cwd).await.unwrap();
    assert!(out.get("cwd").is_none(), "{out}");
    assert_eq!(
        out["stdout"].as_str().unwrap().trim(),
        project.join("sub").to_str().unwrap()
    );
    // Resume/compaction forces a single cwd reminder even when unchanged.
    let reminded = tool_bash_async(
        serde_json::json!({"command":"pwd -P","__cwd_state":state.to_string_lossy(),"__report_cwd":true}),
        cwd,
    )
    .await
    .unwrap();
    assert_eq!(
        reminded["cwd"].as_str().unwrap(),
        project.join("sub").to_str().unwrap()
    );
    // Exiting early keeps the previous directory.
    let early = tool_bash_async(run("cd /; exit 3"), cwd).await.unwrap();
    assert!(early.get("cwd").is_none(), "{early}");
    assert!(tool_bash_async(run("pwd -P"), cwd).await.unwrap()["stdout"]
        .as_str()
        .unwrap()
        .contains("sub"));
    let reset = tool_bash_async(run("cd /"), cwd).await.unwrap();
    assert_eq!(reset["note"], format!("Shell cwd was reset to {cwd}"));
    assert_eq!(reset["cwd"], serde_json::json!(cwd));
    assert_eq!(
        tool_bash_async(run("pwd -P"), cwd).await.unwrap()["stdout"]
            .as_str()
            .unwrap()
            .trim(),
        cwd
    );
    // Without the engine's state file every call starts in the project.
    let plain = tool_bash_async(serde_json::json!({"command":"cd sub && pwd"}), cwd)
        .await
        .unwrap();
    assert!(plain["stdout"].as_str().unwrap().contains("sub"));
    assert_eq!(
        tool_bash_async(serde_json::json!({"command":"pwd -P"}), cwd)
            .await
            .unwrap()["stdout"]
            .as_str()
            .unwrap()
            .trim(),
        cwd
    );
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn concurrent_foreground_bash_calls_preserve_saved_cwd() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().canonicalize().unwrap();
    let sub = project.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let cwd = project.to_str().unwrap();
    let state = project.join("cwd-state");
    let run = |command: &str| serde_json::json!({"command":command,"__cwd_state":state.to_string_lossy()});
    let moved = tool_bash_async(run("cd sub"), cwd).await.unwrap();
    assert_eq!(moved["cwd"], serde_json::json!(sub.to_str().unwrap()));

    let handles: Vec<_> = (0..8)
        .map(|_| tool_bash_async(run("pwd -P"), cwd))
        .collect();
    for result in futures::future::try_join_all(handles).await.unwrap() {
        assert!(result.get("cwd").is_none(), "{result}");
        assert_eq!(
            result["stdout"].as_str().unwrap().trim(),
            sub.to_str().unwrap()
        );
    }
}

/// A batch file captures errorlevel on a separate parsed line before bookkeeping.
fn cmd_cwd_footer(command: &str, state: &str) -> String {
    format!("@echo off\r\n{command}\r\nset \"__dcl_rc=%errorlevel%\"\r\ncd > \"{state}\"\r\nexit /b %__dcl_rc%\r\n")
}

/// PowerShell keeps its directory too; runs where pwsh is installed.
#[cfg(all(test, unix))]
#[tokio::test]
async fn powershell_keeps_its_directory_and_exit_codes() {
    if find_shell("pwsh").is_none() {
        return;
    }
    crate::config::OrchestrationConfig::init_global().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().canonicalize().unwrap();
    std::fs::create_dir(project.join("sub")).unwrap();
    let cwd = project.to_str().unwrap();
    let state = project.join("cwd-state");
    let run = |command: &str| serde_json::json!({"command":command,"shell":"pwsh","__cwd_state":state.to_string_lossy()});
    tool_bash_async(run("Set-Location sub"), cwd).await.unwrap();
    let out = tool_bash_async(run("(Get-Location).ProviderPath"), cwd)
        .await
        .unwrap();
    assert_eq!(
        out["stdout"].as_str().unwrap().trim(),
        project.join("sub").to_str().unwrap(),
        "{out}"
    );
    // A native command's exit code survives the directory bookkeeping.
    let failed = tool_bash_async(run("sh -c 'exit 3'"), cwd).await.unwrap();
    assert_eq!(failed["exit_code"], 3, "{failed}");
    let reset = tool_bash_async(run("Set-Location /"), cwd).await.unwrap();
    assert_eq!(reset["note"], format!("Shell cwd was reset to {cwd}"));
    assert_eq!(
        tool_bash_async(run("(Get-Location).ProviderPath"), cwd)
            .await
            .unwrap()["stdout"]
            .as_str()
            .unwrap()
            .trim(),
        cwd
    );
}

#[cfg(test)]
#[test]
fn search_results_follow_domain_filters() {
    let results = serde_json::json!({"results":[{"url":"https://docs.rs/a"},{"url":"https://www.docs.rs/b"},{"url":"https://example.com/c"},{"url":"not a url"}]});
    let urls = |input: serde_json::Value| {
        let mut value = results.clone();
        filter_search_domains(&mut value, &input);
        value["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["url"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        urls(serde_json::json!({"allowed_domains":["docs.rs"]})),
        ["https://docs.rs/a", "https://www.docs.rs/b"]
    );
    assert_eq!(
        urls(serde_json::json!({"blocked_domains":["www.docs.rs","example.com"]})),
        ["https://docs.rs/a", "not a url"]
    );
    assert_eq!(urls(serde_json::json!({})).len(), 4);
}

/// Saved results, files sent in chats and installed skills can be read without making their
/// folders writable roots.
fn saved_tool_output_path(path: &Path) -> Option<PathBuf> {
    if crate::runtime::confined_workspace().is_some() {
        return None;
    }
    let data = crate::runtime::resolve_default_data_dir()
        .ok()?
        .canonicalize()
        .ok()?;
    let target = path.canonicalize().ok()?;
    // Anchor at the real data directory so a symlink cannot redirect the grant.
    (target.starts_with(data.join("cache/tool-outputs"))
        || in_chat_attachments(&data, &target)
        || crate::large_paste::is_attachment(&data, &target)
        || in_installed_skill(&data, path, &target))
        .then_some(target)
}

/// `data/im/<session>/attachments`, or the one folder older versions used.
fn in_chat_attachments(data: &Path, target: &Path) -> bool {
    target.starts_with(data.join("data/im-attachments"))
        || target.strip_prefix(data.join("data/im")).is_ok_and(|rest| {
            rest.components().nth(1).is_some_and(|part| part.as_os_str() == "attachments")
        })
}

/// The skills in the data directory are the model's to read: loading one names
/// its files. A skill linked from elsewhere counts as a whole, a link inside
/// one does not.
fn in_installed_skill(data: &Path, path: &Path, target: &Path) -> bool {
    let skills = data.join("skills");
    if target.starts_with(&skills) {
        return true;
    }
    path.ancestors().any(|folder| {
        folder
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .is_some_and(|parent| parent == skills)
            && !folder.ends_with("..")
            && folder.canonicalize().is_ok_and(|root| target.starts_with(root))
    })
}

/// Plan and Auto can inspect files anywhere without expanding writable roots.
pub(super) fn resolve_read_path(file_path: &str, cwd: &str) -> Result<String> {
    if path_scope::external_reads() {
        let path = Path::new(file_path);
        return Ok(if path.is_absolute() {
            path.to_path_buf()
        } else {
            Path::new(cwd).join(path)
        }
        .to_string_lossy()
        .into_owned());
    }
    resolve_path(file_path, cwd).or_else(|denied| {
        saved_tool_output_path(&Path::new(cwd).join(file_path))
            .map(|path| path.to_string_lossy().into_owned())
            .ok_or(denied)
    })
}

pub fn resolve_path(file_path: &str, cwd: &str) -> Result<String> {
    let resolved = if Path::new(file_path).is_absolute() {
        PathBuf::from(file_path)
    } else {
        Path::new(cwd).join(file_path)
    };
    if !is_path_allowed(&resolved, cwd) {
        return Err(anyhow!(
            "Path is outside allowed directories: {}",
            resolved.display()
        ));
    }
    Ok(resolved.to_string_lossy().to_string())
}

fn tool_write(input: serde_json::Value, cwd: &str) -> Result<serde_json::Value> {
    let file_path = input["file_path"]
        .as_str()
        .ok_or_else(|| anyhow!("file_path required"))?;
    let content = input["content"]
        .as_str()
        .ok_or_else(|| anyhow!("content required"))?;
    let path = resolve_path(file_path, cwd)?;

    let before = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => Some(fs::read(&path)?),
        Ok(_) => return Err(anyhow!("Write requires a regular file: {path}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let encoded = utf8::encode_utf8(Path::new(&path), content);
    let bytes_written = encoded.len();
    let change = file_change::install(cwd, Path::new(&path), before, encoded.into_bytes(), true, false)?;

    Ok(serde_json::json!({
        "success": true,
        "content": format!("Successfully wrote to {}", path),
        "file_change": change,
        "bytes_written": bytes_written
    }))
}

fn edit_file_path(input: &serde_json::Value) -> Result<&str> {
    input["file_path"]
        .as_str()
        .filter(|path| !path.is_empty())
        .ok_or_else(|| anyhow!("Edit: file_path must be a non-empty string"))
}

/// Non-strict providers may return valid JSON with stray fields. Reject the
/// entire call before applying even the first replacement, including memory edits.
pub(crate) fn validate_edit_keys(input: &serde_json::Value) -> Result<()> {
    fn check(value: &serde_json::Value, root: bool) -> Result<()> {
        let Some(fields) = value.as_object() else {
            return Ok(()); // The normal field parser handles type errors.
        };
        for key in fields.keys() {
            if matches!(key.as_str(), "old_string" | "new_string" | "replace_all")
                || (root && matches!(key.as_str(), "file_path" | "edits"))
            {
                continue;
            }
            anyhow::bail!("unknown field {:?}; use old_string, new_string and optional replace_all for each replacement", key.chars().take(48).collect::<String>());
        }
        Ok(())
    }
    check(input, true).map_err(|e| anyhow!("Edit: {e}"))?;
    if let Some(items) = input["edits"].as_array() {
        for (index, item) in items.iter().enumerate() {
            check(item, false).map_err(|e| anyhow!("Edit: edits[{index}]: {e}"))?;
        }
    }
    Ok(())
}

fn edit_fields(input: &serde_json::Value) -> Result<(&str, &str, bool)> {
    anyhow::ensure!(
        input.is_object(),
        "expected an object with old_string and new_string"
    );
    let old = input["old_string"]
        .as_str()
        .filter(|old| !old.is_empty())
        .ok_or_else(|| {
            anyhow!("old_string must be a non-empty string matching the exact file text")
        })?;
    let new = input["new_string"]
        .as_str()
        .ok_or_else(|| anyhow!(r#"new_string is required. Example: "old_string":"before","new_string":"after". Use "new_string":"" only for intentional deletion"#))?;
    let all = match input.get("replace_all") {
        None => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| anyhow!("replace_all must be true or false"))?,
    };
    Ok((old, new, all))
}

fn tool_edit(input: serde_json::Value, cwd: &str) -> Result<serde_json::Value> {
    if input.get("edits").is_some() {
        return tool_multi_edit(input, cwd);
    }
    validate_edit_keys(&input)?;
    let file_path = edit_file_path(&input)?;
    let exact = file_change::exact_edit("Edit", &input);
    let (old_string, new_string, replace_all) = edit_fields(&input).map_err(|error| {
        anyhow!("Edit: {error}. Provide file_path with either old_string and new_string, or a non-empty edits array of objects with both fields.")
    })?;
    let path = resolve_path(file_path, cwd)?;

    let content = fs::read_to_string(&path)?;
    let (new_content, replacements) =
        match text_edit::replace(&content, old_string, new_string, replace_all) {
            Ok(result) => result,
            Err(error) => {
                return Ok(
                    serde_json::json!({"success":false,"error":error.to_string(),"replacements":0}),
                )
            }
        };
    let change = file_change::install(
        cwd,
        Path::new(&path),
        Some(content.into_bytes()),
        new_content.into_bytes(),
        true,
        exact,
    )?;

    Ok(serde_json::json!({
        "success": true,
        "file_change": change,
        "content": format!("Successfully replaced {} occurrence(s) in {}", replacements, path),
        "replacements": replacements
    }))
}

fn tool_multi_edit(input: serde_json::Value, cwd: &str) -> Result<serde_json::Value> {
    validate_edit_keys(&input)?;
    let file_path = edit_file_path(&input)?;
    anyhow::ensure!(
        ["old_string", "new_string", "replace_all"].iter().all(|key| input.get(*key).is_none()),
        "Edit: provide either old_string and new_string or edits, not both. With edits, put replace_all inside each item."
    );
    let exact = file_change::exact_edit("Edit", &input);
    let edits = input["edits"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "Edit: edits must be a non-empty array of objects with old_string and new_string"
            )
        })?;
    let edits = edits
        .iter()
        .enumerate()
        .map(|(index, edit)| {
            edit_fields(edit).map_err(|error| anyhow!("Edit: edits[{index}]: {error}"))
        })
        .collect::<Result<Vec<_>>>()?;
    let path = resolve_path(file_path, cwd)?;

    let content = fs::read_to_string(&path)?;
    let mut new_content = content.clone();
    let mut total_replacements = 0;
    for (index, (old, new, all)) in edits.into_iter().enumerate() {
        match text_edit::replace(&new_content, old, new, all) {
            Ok((updated, count)) => {
                new_content = updated;
                total_replacements += count;
            }
            Err(error) => {
                return Ok(
                    serde_json::json!({"success":false,"error":format!("Edit {}: {error}", index + 1),"replacements":0}),
                )
            }
        }
    }
    let change = file_change::install(
        cwd,
        Path::new(&path),
        Some(content.into_bytes()),
        new_content.into_bytes(),
        true,
        exact,
    )?;

    Ok(serde_json::json!({
        "success": true,
        "file_change": change,
        "content": format!("Successfully applied {} edits to {}", total_replacements, path),
        "replacements": total_replacements
    }))
}

fn tool_ask_user_question(input: serde_json::Value) -> Result<serde_json::Value> {
    let question = input["question"]
        .as_str()
        .ok_or_else(|| anyhow!("question required"))?;
    let options = input["options"]
        .as_array()
        .ok_or_else(|| anyhow!("options array required"))?;

    if options.is_empty() {
        return Ok(serde_json::json!({
            "content": "Question must have at least one option",
            "is_error": true
        }));
    }

    let description = input["description"].as_str().unwrap_or("");
    let multi_select = input["multiSelect"].as_bool().unwrap_or(false);

    let options_list: Vec<serde_json::Value> = options
        .iter()
        .map(|opt| {
            serde_json::json!({
                "label": opt["label"].as_str().unwrap_or(""),
                "description": opt["description"].as_str().unwrap_or("")
            })
        })
        .collect();

    Ok(serde_json::json!({
        "type": "ask_user_question",
        "question": question,
        "description": description,
        "options": options_list,
        "multiSelect": multi_select,
        "content": format!("Waiting for user response to: {}", question),
        "requires_user_input": true
    }))
}

/// The size at which the model saw the last full-screen capture, and the size
/// of the capture itself, the unit of mouse coordinates.
static SCREEN_VIEW: std::sync::Mutex<Option<[(u32, u32); 2]>> = std::sync::Mutex::new(None);

fn remember_screen_view(encoded: &str) {
    use base64::Engine as _;
    let size = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()
        .and_then(|bytes| {
            image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .ok()?
                .into_dimensions()
                .ok()
        });
    if let Some((width, height)) = size {
        let seen = crate::native_engine::image_context::seen_size(width, height);
        *SCREEN_VIEW.lock().unwrap_or_else(|e| e.into_inner()) = Some([seen, (width, height)]);
    }
}

/// Maps a point in the image the model saw to the screen.
fn screen_point([seen, screen]: [(u32, u32); 2], x: i64, y: i64) -> Result<(i32, i32)> {
    let axis = |value: i64, seen: u32, screen: u32| {
        (0..i64::from(seen))
            .contains(&value)
            // The centre of the seen pixel.
            .then(|| ((2 * value + 1) * i64::from(screen) / (2 * i64::from(seen))) as i32)
    };
    axis(x, seen.0, screen.0)
        .zip(axis(y, seen.1, screen.1))
        .ok_or_else(|| {
            anyhow!(
                "Point ({x}, {y}) is outside the {}x{} screenshot",
                seen.0,
                seen.1
            )
        })
}

fn tool_computer_control(input: serde_json::Value) -> Result<serde_json::Value> {
    sync_runtime::run(tool_computer_control_async(input))
}

async fn tool_computer_control_async(mut input: serde_json::Value) -> Result<serde_json::Value> {
    use crate::computer_control::{
        ComputerAction, ComputerActionType, ComputerUseConfig, ComputerUseManager, MouseButton,
        ScreenCoordinate,
    };

    let action_type_str = input["action_type"]
        .as_str()
        .ok_or_else(|| anyhow!("action_type required"))?
        .to_owned();
    let action_type_str = action_type_str.as_str();

    let action_type = match action_type_str {
        "MouseMove" => ComputerActionType::MouseMove,
        "MouseClick" => ComputerActionType::MouseClick,
        "MouseDown" => ComputerActionType::MouseDown,
        "MouseUp" => ComputerActionType::MouseUp,
        "MouseScroll" => ComputerActionType::MouseScroll,
        "KeyPress" => ComputerActionType::KeyPress,
        "KeyDown" => ComputerActionType::KeyDown,
        "KeyUp" => ComputerActionType::KeyUp,
        "TypeText" => ComputerActionType::TypeText,
        "Screenshot" => ComputerActionType::Screenshot,
        "Wait" => ComputerActionType::Wait,
        _ => {
            return Ok(serde_json::json!({
                "error": format!("Unknown action_type: {}", action_type_str),
                "is_error": true
            }))
        }
    };

    let point = input
        .get("coordinate")
        .and_then(|c| Some((c.get("x")?.as_i64()?, c.get("y")?.as_i64()?)));
    let coordinate = match point {
        Some((x, y)) => {
            let view = *SCREEN_VIEW.lock().unwrap_or_else(|e| e.into_inner());
            let view = view.ok_or_else(|| {
                anyhow!("Take a Screenshot first: coordinates are pixels in the latest screenshot")
            })?;
            let (x, y) = screen_point(view, x, y)?;
            input["coordinate"] = serde_json::json!({ "x": x, "y": y });
            Some(ScreenCoordinate { x, y })
        }
        None => None,
    };

    let button = input["button"].as_str().and_then(|b| match b {
        "Left" => Some(MouseButton::Left),
        "Right" => Some(MouseButton::Right),
        "Middle" => Some(MouseButton::Middle),
        "Back" => Some(MouseButton::Back),
        "Forward" => Some(MouseButton::Forward),
        _ => None,
    });

    let action = ComputerAction {
        action_type,
        coordinate,
        button,
        key: input["key"].as_str().map(|s| s.to_string()),
        text: input["text"].as_str().map(|s| s.to_string()),
        scroll_y: input["scroll_y"].as_i64().map(|v| v as i32),
        scroll_x: input["scroll_x"].as_i64().map(|v| v as i32),
        duration_ms: input["duration_ms"].as_u64(),
    };

    // Over SSH only the signed helper holds the desktop permissions.
    #[cfg(target_os = "macos")]
    let delegated = cua_repl::global_control_via_helper(&action, &input).await?;
    #[cfg(not(target_os = "macos"))]
    let delegated = None;
    let result = match delegated {
        Some(result) => result,
        None => {
            ComputerUseManager::new(ComputerUseConfig::default())
                .execute_action(action)
                .await?
        }
    };
    let mut warning = None;
    let error = if result.success {
        warning = result.error;
        None
    } else {
        result.error
    };
    let screenshot = result
        .screenshot
        .as_deref()
        .filter(|data| !data.is_empty())
        .map(|data| {
            remember_screen_view(data);
            let directory = crate::data_layout::DataLayout::from_root(
                &crate::runtime::resolve_default_data_dir()?,
            )
            .screenshots();
            screenshot_file::save(&directory, data)
        })
        .transpose();
    let screenshot = match screenshot {
        Err(e) if result.success && action_type_str != "Screenshot" => {
            warning = Some(format!(
                "Cannot save screenshot: {e}. Verify the UI before retrying input."
            ));
            None
        }
        other => other?,
    };
    if action_type_str == "Screenshot" && result.success && screenshot.is_none() {
        return Err(anyhow!("Screenshot capture returned no image"));
    }

    Ok(serde_json::json!({
        "success": result.success,
        "action": action_type_str,
        "screenshot_path": screenshot.as_ref().map(|(path, _)| path),
        "mime_type": screenshot.as_ref().map(|(_, mime)| mime),
        "error": error,
        "warning": warning,
        "duration_ms": result.duration_ms,
    }))
}

/// bash and zsh can make a pipeline report an earlier command's failure, so
/// `failing | head` no longer looks successful. `sh` (dash) has no pipefail.
fn pipeline_failure_flag(flag: &str, shell: &str, wsl: bool) -> bool {
    flag == "-c" && !wsl && matches!(shell, "bash" | "zsh")
}

/// A minimal sh cannot propagate a pipeline status. Ignore ordinary quoted
/// arguments, escaped separators and logical OR when checking for a pipe.
fn needs_pipefail(command: &str) -> bool {
    let mut chars = command.chars().peekable();
    let mut quote = None;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if q == c => quote = None,
            (Some('\''), _) => (),
            (_, '\\') => {
                chars.next();
            }
            // Substitutions can contain pipelines even in a double-quoted word.
            (_, '`') => return command.contains('|'),
            (_, '$') if chars.peek() == Some(&'(') => return command.contains('|'),
            (None, '\'' | '"') => quote = Some(c),
            (None, '|') if chars.peek() == Some(&'|') => {
                chars.next();
            }
            (None, '|') => return true,
            _ => (),
        }
    }
    false
}

/// PowerShell 7.4 surfaces native pipeline failures as error records. Older
/// engines expose only LASTEXITCODE, so two native stages would lose a status.
fn pinned_powershell(command: &str) -> String {
    const FOOTER: &str = r#"
$__dcl_ok = $?
if ($LASTEXITCODE) { exit $LASTEXITCODE }
if (-not $__dcl_ok) { exit 1 }
}
if ($PSVersionTable.PSVersion -ge [version]'7.4') {
    $PSNativeCommandUseErrorActionPreference = $true
    $ErrorActionPreference = 'Stop'
} else {
    foreach ($pipe in $__dcl_run.Ast.FindAll({param($a) $a -is [System.Management.Automation.Language.PipelineAst] -and $a.PipelineElements.Count -gt 1}, $true)) {
        $native = 0
        foreach ($stage in $pipe.PipelineElements) {
            if ($stage -isnot [System.Management.Automation.Language.CommandAst]) { continue }
            $name = $stage.GetCommandName()
            $cmd = if ($name) { Get-Command $name -ErrorAction SilentlyContinue | Select-Object -First 1 }
            if ($cmd -is [System.Management.Automation.AliasInfo]) { $cmd = $cmd.ResolvedCommand }
            if (!$cmd -or $cmd.CommandType -ne 'Cmdlet') { $native++ }
        }
        if ($native -gt 1) {
            [Console]::Error.WriteLine('This PowerShell exposes only the last native exit code. Use a single native stage, Bash with pipefail, or PowerShell 7.4+.')
            exit 1
        }
    }
}
try { . $__dcl_run } catch {
    [Console]::Error.WriteLine($_)
    if ($_.Exception.ExitCode) { exit $_.Exception.ExitCode }
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    exit 1
}"#;
    utf8::powershell_command(&format!("$__dcl_run = {{\n{command}\n{FOOTER}"))
}

/// Monitor is a Bash `run_in_background` call with a different finishing step.
/// The model's input becomes the Bash-shaped input the shell path expects;
/// `__monitor_timeout_ms` tells that path to start a monitor instead.
fn monitor_input(mut input: serde_json::Value) -> Result<serde_json::Value> {
    if input.get("detach").and_then(serde_json::Value::as_bool) == Some(true) {
        anyhow::bail!("Monitor does not accept detach: it already runs in the background");
    }
    let max_timeout_ms = monitor::MAX_TIMEOUT.as_millis() as u64;
    let timeout_ms = match input.get("timeout_ms").filter(|value| !value.is_null()) {
        Some(value) => value
            .as_u64()
            .filter(|ms| (1_000..=max_timeout_ms).contains(ms))
            .ok_or_else(|| anyhow!("Monitor timeout_ms must be between 1000 and 3600000"))?,
        None => monitor::DEFAULT_TIMEOUT.as_millis() as u64,
    };
    let max_runtime_ms = input.get("max_runtime_ms").filter(|value| !value.is_null());
    if let Some(value) = max_runtime_ms {
        let limit = monitor::MAX_RUNTIME.as_millis() as u64;
        anyhow::ensure!(
            value
                .as_u64()
                .is_some_and(|ms| ms > timeout_ms && ms <= limit),
            "Monitor max_runtime_ms must be an integer greater than timeout_ms and at most {limit}"
        );
    }
    input["run_in_background"] = serde_json::json!(true);
    input["__monitor_timeout_ms"] = serde_json::json!(timeout_ms);
    Ok(input)
}

pub(crate) fn bash_call_directory(input: &serde_json::Value, cwd: &str) -> Result<Option<String>> {
    let Some(value) = input.get("cwd").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let path = value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("Bash cwd must be a nonempty directory path"))?;
    let root = dunce::canonicalize(cwd)?;
    let dir = dunce::canonicalize(root.join(path))
        .map_err(|error| anyhow!("Cannot resolve Bash cwd {path}: {error}"))?;
    anyhow::ensure!(
        is_shell_cwd_allowed(&dir, cwd),
        "Bash cwd is outside the authorized directories: {path} (workspace: {cwd})"
    );
    anyhow::ensure!(dir.is_dir(), "Bash cwd is not a directory: {path}");
    Ok(Some(
        dir.into_os_string()
            .into_string()
            .map_err(|_| anyhow!("Bash cwd is not a UTF-8 path"))?,
    ))
}

pub(crate) async fn tool_bash_async(
    mut input: serde_json::Value,
    cwd: &str,
) -> Result<serde_json::Value> {
    if crate::subprocess::off() {
        // Only the built-in shell runs here, and only as part of this process.
        let other = input["shell"].as_str().is_some_and(|shell| shell != "brush");
        let apart = input["detach"] == true
            || input["interaction"] == "pty"
            || input["__sandbox"].is_object()
            || bash_process::OBSERVATION.try_with(|_| ()).is_ok();
        if other || apart {
            crate::subprocess::check()?;
        }
        input["shell"] = "brush".into();
    }
    let one_off = bash_call_directory(&input, cwd)?;
    if one_off.is_some() {
        // Neither a parallel batch snapshot nor a saved cd may override a one-off call.
        if let Some(fields) = input.as_object_mut() {
            fields.remove("__cwd_state");
            fields.remove("__cwd_start");
        }
    }
    let cwd = one_off.as_deref().unwrap_or(cwd);
    let command = input["command"]
        .as_str()
        .ok_or_else(|| anyhow!("command required"))?;
    // Milliseconds, like the reference CLI. Background tasks may run longer.
    let background = input["run_in_background"].as_bool().unwrap_or(false);
    // A detached command is an unmanaged service: it must outlive this call.
    let detach = input["detach"].as_bool().unwrap_or(false);
    anyhow::ensure!(!(detach && background), "detach and run_in_background are mutually exclusive: run_in_background is a managed task, detach is an unmanaged service");
    anyhow::ensure!(
        !(detach && input["timeout"].is_number()),
        "A detached command is not waited for, so timeout has no effect; remove it"
    );
    // A foreground sleep while managed work of this session is running keeps
    // the turn busy for no reason: the completion notification wakes the model
    // anyway. Background calls and unmanaged detached services are never
    // blocked, and a sleep that is only an argument or quoted text is not a wait.
    if !background && !detach {
        if let Some(message) = managed_work::foreground_wait_refusal(command) {
            return Ok(serde_json::json!({
                "error": message,
                "is_error": true,
                "blocked": true
            }));
        }
    }
    if let Some(message) = repositories::clone_notice(command, Path::new(cwd)) {
        return Ok(serde_json::json!({
            "error": message,
            "is_error": true,
            "blocked": true
        }));
    }
    // A managed stdin pipe is an explicit opt-in and belongs to a background
    // task; ordinary and foreground calls keep their historical null stdin.
    let pty_size = pty_bash::validate(&input)?;
    let interaction = match input.get("interaction").filter(|value| !value.is_null()) {
        None => background_shell::Interaction::None,
        Some(value) if value == "pipe" => {
            anyhow::ensure!(
                background,
                "Bash interaction:\"pipe\" needs run_in_background:true: the pipe belongs to a managed background task"
            );
            background_shell::Interaction::StdinPipe
        }
        Some(value) if value == "pty" => background_shell::Interaction::None,
        Some(other) => anyhow::bail!("Bash interaction must be pipe or pty; got {other}"),
    };
    let timeout_ms = match input.get("timeout").filter(|value| !value.is_null()) {
        Some(value) => value
            .as_f64()
            .filter(|ms| ms.is_finite() && *ms >= 1.0)
            .ok_or_else(|| anyhow!("Bash timeout must be a positive number of milliseconds"))?
            as u64,
        None => default_bash_timeout_secs() * 1000,
    };
    let max_ms = if background { 86_400_000 } else { 600_000 };
    // In a managed session, a foreground call automatically moves to the
    // background on timeout instead of killing the process. Clamping a
    // >600000 ms foreground timeout (up to the 24h ceiling) avoids rejecting
    // long build commands up front.
    let timeout_ms = if !background
        && timeout_ms > max_ms
        && timeout_ms <= 86_400_000
        && background_shell::has_managed_session()
    {
        max_ms
    } else {
        anyhow::ensure!(
            timeout_ms <= max_ms,
            "Bash timeout must be at most {max_ms} milliseconds (for longer runs set run_in_background: true or omit timeout to auto-background on timeout)"
        );
        timeout_ms
    };
    let pinned = bash_process::OBSERVATION.try_with(|_| ()).is_ok();
    // A long transfer goes on in the background, where the user can follow it
    // and the model can do other work. Vault access ends with the foreground
    // call, so a command that uses it has to finish there.
    let timeout_ms = if !background
        && !detach
        && !pinned
        && background_shell::has_managed_session()
        && !command.contains("vault")
        && command_kind::is_file_transfer(command)
    {
        timeout_ms.min(TRANSFER_FOREGROUND_MS)
    } else {
        timeout_ms
    };
    let timeout = std::time::Duration::from_millis(timeout_ms);
    let settings = background_shell::shell_settings()?;
    // Built-in brush serves plain commands. A PTY needs a real shell as its
    // session leader and a pinned test command a real process tree to
    // observe, so when brush is only the default those use Bash.
    // Detached and sandboxed brush runs as `<exe> brush`; a host that does
    // not register that role (an embedding library, a test binary) uses Bash.
    let brush_role_missing = !brush_shell::internal_role_enabled()
        && (detach || input.get("__sandbox").is_some_and(|policy| policy.is_object()));
    let shell = match input["shell"].as_str() {
        None if settings.tool_default == "brush"
            && (pinned || pty_size.is_some() || brush_role_missing) =>
        {
            Some("bash")
        }
        shell => shell,
    };
    let resolved = if pinned && matches!(shell.unwrap_or(&settings.tool_default), "bash" | "sh") {
        // A plain sh is sufficient for a single command on minimal hosts.
        settings.resolve(Some("bash"), false).or_else(|_| {
            settings.resolve(Some(if cfg!(windows) { "powershell" } else { "sh" }), false)
        })?
    } else {
        settings.resolve(shell, false)?
    };
    let shell_type = resolved.name.as_str();
    #[cfg(windows)]
    if pty_size.is_some() {
        // Reject before WSL path translation/launch or cmd raw_arg building.
        // Command::get_args cannot describe which Windows arguments were raw.
        anyhow::ensure!(
            resolved.wsl.is_none(),
            "ConPTY managed tasks do not support WSL process-tree cleanup; no process was started"
        );
        anyhow::ensure!(resolved.command_flag != "/C",
            "ConPTY managed tasks do not support cmd raw command-line quoting yet; select PowerShell/pwsh or Git Bash. No process was started");
    }

    if !path_scope::bypass_permissions()
        && !path_scope::approved_auto_command(command)
        && is_dangerous_command(command)
    {
        return Ok(serde_json::json!({
            "error": "Command blocked by security filter: dangerous command detected",
            "is_error": true,
            "blocked": true
        }));
    }

    let shell = resolved.program;
    let flag = resolved.command_flag.to_string();

    let actual_shell = if pinned && Path::new(&shell).file_stem().is_some_and(|s| s == "sh") {
        "sh"
    } else {
        shell_type
    };
    if pinned {
        match actual_shell {
            "sh" => anyhow::ensure!(!needs_pipefail(command), "A pinned pipeline needs Bash with pipefail; run a single command on this sh-only host"),
            "bash" | "zsh" | "powershell" | "pwsh" | "wsl" => (),
            _ => anyhow::bail!("Select Bash or PowerShell for a pinned test command"),
        }
    }
    // The result names the request next to the executable that actually ran, so
    // the model renderer can report a silent fallback (for example pwsh being
    // served by powershell.exe) without exposing the path on every call.
    let requested_shell = input["shell"].as_str().map(str::to_owned);
    // A managed shell records this in the task, so a later TaskGet can compare
    // it with `shell_path` and report the same fallback.
    let display_shell = requested_shell.as_deref().unwrap_or(actual_shell);
    let annotate = |mut result: serde_json::Value| {
        if let Some(dir) = &one_off {
            result["start_cwd"] = serde_json::json!(dir);
        }
        // Built-in `brush` runs in-process and has no external executable path.
        if shell_type != "brush" {
            result["shell_path"] = serde_json::json!(shell);
        }
        if result.get("shell").is_some() {
            if let Some(requested) = &requested_shell {
                result["shell"] = serde_json::json!(requested);
            }
        }
        result
    };
    let brush_needs_subprocess = shell_type == "brush"
        && (detach
            || input
                .get("__sandbox")
                .is_some_and(|policy| policy.is_object()));
    if shell_type == "brush" && !brush_needs_subprocess {
        anyhow::ensure!(
            pty_size.is_none(),
            "PTY interaction is unavailable with brush; select git-bash or pwsh"
        );
        anyhow::ensure!(
            Path::new(cwd).is_dir(),
            "Shell working directory does not exist: {cwd}"
        );
        if background {
            let env_script = background_shell::session_environment()?;
            let description = input["description"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
                .unwrap_or(command);
            if let Some(timeout_ms) = input
                .get("__monitor_timeout_ms")
                .and_then(serde_json::Value::as_u64)
            {
                let result = monitor::start_brush_with_runtime_limit(
                    command.to_owned(),
                    PathBuf::from(cwd),
                    env_script,
                    description,
                    command,
                    std::time::Duration::from_millis(timeout_ms),
                    input["max_runtime_ms"]
                        .as_u64()
                        .map(std::time::Duration::from_millis),
                )?;
                return Ok(annotate(result));
            }
            let result = background_shell::start_brush(
                PathBuf::from(cwd),
                input
                    .get("timeout")
                    .filter(|value| !value.is_null())
                    .map(|_| timeout),
                env_script,
                display_shell,
                description,
                command,
                interaction,
            )?;
            return Ok(annotate(result));
        }
        let cwd_state = input["__cwd_state"].as_str().map(PathBuf::from);
        let defer_cwd_persist = input["__cwd_defer_persist"].as_bool().unwrap_or(false);
        let saved_cwd = |state: &PathBuf| {
            fs::read_to_string(state)
                .ok()
                .map(|text| text.trim_start_matches('\u{feff}').trim().to_owned())
        };
        let batch_start_cwd = input["__cwd_start"]
            .as_str()
            .map(str::trim)
            .filter(|saved| {
                !saved.is_empty()
                    && Path::new(saved).is_dir()
                    && is_path_allowed(Path::new(saved), cwd)
            })
            .map(str::to_owned);
        let saved_before = cwd_state.as_ref().and_then(saved_cwd);
        let report_initial = cwd_state.is_some()
            && !saved_before
                .as_deref()
                .is_some_and(|saved| Path::new(saved).is_dir() && is_path_allowed(Path::new(saved), cwd));
        let safe_cwd = match batch_start_cwd.as_deref().or(saved_before.as_deref()) {
            Some(saved) if Path::new(saved).is_dir() && is_path_allowed(Path::new(saved), cwd) => {
                saved.to_owned()
            }
            _ => cwd.to_owned(),
        };
        let env_script = background_shell::session_environment()?;
        let description = input["description"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or(command);
        let out = match background_shell::run_foreground_brush(
            command,
            PathBuf::from(&safe_cwd),
            timeout,
            env_script,
            display_shell,
            description,
        )
        .await?
        {
            background_shell::ForegroundBrushOutcome::Completed(out) => out,
            background_shell::ForegroundBrushOutcome::Promoted(promoted) => {
                return Ok(annotate(promoted));
            }
        };
        let success = out.succeeded();
        let no_failure = out.no_failure;
        let stderr = if out.timed_out && is_unfiltered_recursive_grep(command) {
            format!(
                "{} Hint: recursive grep scans ignored build artifacts (target/, node_modules/); use the built-in Grep tool or rg instead.",
                out.stderr
            )
        } else {
            out.stderr
        };
        let mut result = annotate(serde_json::json!({
            "stdout": out.stdout,
            "stderr": stderr,
            "exit_code": out.exit_code,
            "success": success,
            "timed_out": out.timed_out,
            "shell": display_shell,
            "stdout_truncated": out.stdout_truncated,
            "stderr_truncated": out.stderr_truncated,
            "duration_ms": out.duration_ms,
        }));
        if let Some(reason) = no_failure {
            result["no_failure"] = serde_json::json!(reason);
        }
        if let Some(todos) = brush_todo::take_snapshot() {
            result["todo_snapshot"] = todos;
        }
        let force_report_cwd = input["__report_cwd"].as_bool().unwrap_or(false);
        if !out.timed_out {
        if let Some(state) = &cwd_state {
            let moved = out.working_dir.to_string_lossy().into_owned();
            let reset = !is_path_allowed(Path::new(&moved), cwd);
            if reset {
                if !defer_cwd_persist {
                    let _ = fs::remove_file(state);
                }
                if let Some(object) = result.as_object_mut() {
                    object.insert(
                        "note".into(),
                        serde_json::json!(format!("Shell cwd was reset to {cwd}")),
                    );
                    object.insert("cwd".into(), serde_json::json!(cwd));
                    object.insert("cwd_changed".into(), serde_json::json!(true));
                    if defer_cwd_persist {
                        object.insert(
                            "__cwd_commit".into(),
                            serde_json::json!({
                                "state": state.to_string_lossy(),
                                "reset": true,
                                "changed": true,
                                "success": success,
                            }),
                        );
                    }
                }
            } else {
                let moved_changed = !same_directory(&moved, &safe_cwd);
                let changed = report_initial || moved_changed;
                if !defer_cwd_persist {
                    if changed || !state.exists() {
                        if let Some(parent) = state.parent() {
                            let _ = fs::create_dir_all(parent);
                        }
                        let _ = fs::write(state, format!("{moved}\n"));
                    }
                } else if moved_changed || !state.exists() {
                    if let Some(object) = result.as_object_mut() {
                        object.insert(
                            "__cwd_commit".into(),
                            serde_json::json!({
                                "state": state.to_string_lossy(),
                                "cwd": moved,
                                "reset": false,
                                "changed": moved_changed,
                                "success": success,
                            }),
                        );
                    }
                }
                // The environment reminder already names the workspace root, so
                // an unchanged directory is only news when it is somewhere else.
                if (changed || force_report_cwd)
                    && (moved_changed || !same_directory(&moved, cwd))
                {
                    if let Some(object) = result.as_object_mut() {
                        object.insert("cwd".into(), serde_json::json!(moved));
                        if moved_changed {
                            object.insert("cwd_changed".into(), serde_json::json!(true));
                        }
                    }
                }
            }
        }
        }
        annotate_shell_directory(command, &safe_cwd, cwd_state.is_some(), &mut result);
        return Ok(result);
    }
    if resolved.wsl.is_some()
        && input
            .get("__sandbox")
            .is_some_and(|policy| policy.is_object())
    {
        return Err(anyhow!("The configured sandbox cannot isolate WSL commands; select a supported shell or change the sandbox configuration explicitly"));
    }
    let (shell_exe, brush_role_arg) = if brush_needs_subprocess {
        anyhow::ensure!(
            brush_shell::internal_role_enabled(),
            "This binary does not support brush subprocess roles; pass shell: \"git-bash\" or \"pwsh\""
        );
        // A sandbox wrapper doing the exec would interpret /proc/self as itself.
        let exe = if input["__sandbox"].is_object() && input["dangerouslyDisableSandbox"] != true {
            crate::executable::installed()?
        } else {
            crate::executable::private()?
        };
        (
            exe.to_string_lossy().into_owned(),
            Some(brush_shell::BRUSH_SUBCOMMAND),
        )
    } else {
        (shell.clone(), None)
    };
    // A sandbox that is on only by default does not cover PTY sessions (an
    // explicit one was refused by pty_bash::validate): the PTY owner must be
    // the shell's session leader.
    let sandbox_policy = input
        .get("__sandbox")
        .filter(|policy| policy.is_object())
        .filter(|policy| pty_size.is_none() || policy["explicit"] != false);
    let mut placeholders = sandbox::Placeholders::default();
    let mut cmd = match sandbox_policy {
        Some(policy) if input["dangerouslyDisableSandbox"] == true => {
            anyhow::ensure!(policy["allow_unsandboxed"] != false, "Running commands outside the sandbox is disabled by sandbox.allowUnsandboxedCommands");
            let mut cmd = Command::new(&shell_exe);
            if let Some(role) = brush_role_arg {
                cmd.arg(role);
            }
            cmd
        }
        Some(policy) => {
            let (program, args, held) = sandbox::wrap(policy, &shell_exe)?;
            placeholders = held;
            let mut cmd = Command::new(program);
            cmd.args(args);
            sandbox::harden(&mut cmd, policy);
            if let Some(role) = brush_role_arg {
                cmd.arg(role);
            }
            cmd
        }
        // Android: run the shell inside the installed Ubuntu environment.
        None if !cfg!(windows) && matches!(shell_type.to_lowercase().as_str(), "bash" | "sh") => {
            match linux_env::active() {
                Some(env) => env.bash_command(cwd),
                None => Command::new(&shell_exe),
            }
        }
        None => {
            let mut cmd = Command::new(&shell_exe);
            if let Some(role) = brush_role_arg {
                cmd.arg(role);
            }
            cmd
        }
    };
    // Dropping a cancelled/expired turn must also stop its shell command.
    cmd.kill_on_drop(true);
    // A shell is a separate session: the worker's host-private variables must
    // not reach it, nor the nested CLI or test runner it may start.
    crate::services::background_sessions::strip_internal_env(&mut cmd);

    // Expose `dc-glob`, `dc-read`, and `rg` to non-`brush` host shells via
    // lightweight PATH shims forwarding to `dcl tool <name>`.
    // The other commands need the host: an MCP connection, the session, the Vault.
    for name in [
        brush_mcp::BRUSH_MCP_ADDR_ENV,
        brush_mcp::BRUSH_MCP_TOKEN_ENV,
        shell_files::ENV,
        brush_todo::ROOT_ENV,
        brush_todo::SESSION_ENV,
        brush_todo::RECEIPT_ENV,
    ] {
        // A dcl started from another one's shell must not pass on that one's.
        cmd.env_remove(name);
    }
    let bridged = !detach && resolved.wsl.is_none();
    let mcp = brush_mcp::current().filter(|_| bridged);
    let mcp_commands = mcp.as_ref().map(|ctx| ctx.command_names());
    let vault_access = (bridged && !background && !brush_needs_subprocess)
        .then(|| vault::ShellAccess::for_command(&command))
        .flatten();
    let mut bridge = None;
    let files = bridged && !background && shell_files::current().is_some();
    let todos = bridged && command.contains("dc-todo-") && brush_todo::task_context().is_some();
    if mcp.is_some() || vault_access.is_some() || files || todos {
        match brush_mcp::start_bridge(mcp, vault_access).await {
            Ok(started) => {
                cmd.env(brush_mcp::BRUSH_MCP_ADDR_ENV, &started.addr);
                cmd.env(brush_mcp::BRUSH_MCP_TOKEN_ENV, &started.token);
                if files {
                    cmd.env(shell_files::ENV, "1");
                }
                bridge = Some(started);
            }
            Err(err) => tracing::debug!(%err, "Could not start the shell command bridge"),
        }
    }
    // A child process cannot see this task's session, so it is passed on
    // for `dc-todo-read`/`dc-todo-write`.
    let mut todo_receipt = None;
    if bridged {
        if let Some(todo) = brush_todo::task_context() {
            cmd.env(brush_todo::ROOT_ENV, &todo.root);
            cmd.env(brush_todo::SESSION_ENV, &todo.session);
            if !background {
                todo_receipt = todo.child_receipt();
                if let Some(file) = &todo_receipt {
                    cmd.env(brush_todo::RECEIPT_ENV, file.path());
                }
            }
        }
    }
    if resolved.wsl.is_none() {
        if let Some(shim_dir) = crate::runtime::resolve_default_data_dir()
            .ok()
            .and_then(|data_dir| brush_shell::ensure_non_brush_tool_shims(&data_dir))
        {
            let mcp_shims = mcp_commands
                .filter(|_| !brush_needs_subprocess)
                .and_then(|names| brush_shell::ensure_mcp_shims(&shim_dir, &names));
            let mut paths = vec![shim_dir];
            paths.extend(mcp_shims);
            cmd.envs(brush_shell::tool_shim_env(paths));
        }
    }

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    anyhow::ensure!(
        Path::new(cwd).is_dir(),
        "Shell working directory does not exist: {cwd}"
    );
    let safe_cwd = cwd.to_owned();
    // Like the reference CLI, a foreground shell keeps its working directory
    // between calls; the engine passes a per-session state file.
    let shell_name = actual_shell.to_lowercase();
    let powershell = flag == "-Command";
    let cmd_shell = flag == "/C" && cfg!(windows);
    let cwd_state = input["__cwd_state"]
        .as_str()
        .map(PathBuf::from)
        .map(|state| {
            if let Some(wsl) = &resolved.wsl {
                use std::hash::{Hash, Hasher};
                let mut hash = std::collections::hash_map::DefaultHasher::new();
                wsl.distribution.hash(&mut hash);
                state.with_extension(format!("wsl-{:016x}", hash.finish()))
            } else {
                state
            }
        })
        .filter(|_| {
            !background
                && (powershell
                    || cmd_shell
                    || (flag == "-c"
                        && matches!(shell_name.as_str(), "bash" | "brush" | "sh" | "zsh" | "wsl")))
        });
    let saved_cwd = |state: &PathBuf| {
        fs::read_to_string(state)
            .ok()
            .map(|text| text.trim_start_matches('\u{feff}').trim().to_owned())
    };
    let defer_cwd_persist = input["__cwd_defer_persist"].as_bool().unwrap_or(false);
    let batch_start_cwd = if resolved.wsl.is_none() {
        input["__cwd_start"]
            .as_str()
            .map(str::trim)
            .filter(|saved| {
                !saved.is_empty()
                    && Path::new(saved).is_dir()
                    && is_path_allowed(Path::new(saved), cwd)
            })
            .map(str::to_owned)
    } else {
        None
    };
    let saved_before = cwd_state.as_ref().and_then(saved_cwd);
    let report_initial = cwd_state.is_some()
        && !saved_before.as_deref().is_some_and(|saved| {
            Path::new(saved).is_dir() && is_path_allowed(Path::new(saved), cwd)
        });
    let safe_cwd = match batch_start_cwd.as_deref().or(saved_before.as_deref()) {
        Some(saved) if Path::new(saved).is_dir() && is_path_allowed(Path::new(saved), cwd) => {
            saved.to_owned()
        }
        _ => safe_cwd,
    };

    let raw_command = command.to_owned();
    let command = if flag == "-Command" {
        cmd.args(["-NoProfile", "-NonInteractive"]);
        if pinned {
            pinned_powershell(command)
        } else {
            utf8::powershell_command(command)
        }
    } else if pinned && resolved.wsl.is_some() {
        format!("set -o pipefail || exit 1\n{command}")
    } else if flag == "/C" && cfg!(windows) {
        utf8::cmd_command(command)
    } else {
        command.to_string()
    };
    let command = if !cfg!(windows) || resolved.wsl.is_some() {
        match background_shell::session_environment()? {
            Some(script)
                if matches!(
                    shell_type.to_lowercase().as_str(),
                    "bash" | "sh" | "zsh" | "wsl"
                ) =>
            {
                format!(
                    "{{\n{script}\n}} && eval '{}'",
                    command.replace('\'', "'\"'\"'")
                )
            }
            // Upstream injects the session environment only through its bash
            // provider; other shells keep working without it.
            Some(_) => {
                tracing::warn!(
                    shell = %shell_type,
                    "Session environment files apply to bash, sh and zsh; running without one"
                );
                command
            }
            None => command,
        }
    } else {
        command
    };
    struct CwdCaptureFile(PathBuf);
    impl Drop for CwdCaptureFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let cwd_capture = cwd_state.as_ref().map(|state| {
        if let Some(parent) = state.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let name = state
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("shell-cwd");
        CwdCaptureFile(
            state.with_file_name(format!(".{name}.tmp.{}", uuid::Uuid::new_v4())),
        )
    });
    let command = match &cwd_capture {
        // Let Brush report its final directory without appending a script
        // footer that would overwrite its no-match status.
        Some(capture) if brush_role_arg.is_some() => {
            cmd.arg("--cwd-output").arg(&capture.0);
            command
        }
        // Each call writes its ending directory to a per-call temp file so
        // concurrent read-only foreground calls never truncate the shared state.
        // A command that exits early leaves the temp file unwritten and keeps
        // the previous directory.
        Some(capture) if resolved.wsl.is_some() => {
            let path =
                crate::services::wsl::linux_path(resolved.wsl.as_ref().unwrap(), &capture.0)
                    .await?;
            format!("{command}\n__dcl_status=$?\nwslpath -w \"$PWD\" > '{}' 2>/dev/null\nexit $__dcl_status", path.replace('\'', "'\"'\"'"))
        }
        Some(capture) if powershell => format!(
            "{command}\n$__dcl_ok = $?; $__dcl_code = $global:LASTEXITCODE\ntry {{ [System.IO.File]::WriteAllText('{}', (Get-Location).ProviderPath) }} catch {{}}\nif (-not $__dcl_ok) {{ if ($__dcl_code) {{ exit $__dcl_code }} else {{ exit 1 }} }}",
            capture.0.to_string_lossy().replace('\'', "''")
        ),
        Some(capture) if cmd_shell => cmd_cwd_footer(&command, &capture.0.to_string_lossy()),
        // Git Bash on Windows prints C:/... with -W; elsewhere -P is the path.
        Some(capture) => format!(
            "{command}\n__dcl_status=$?\n{} > '{}' 2>/dev/null\nexit $__dcl_status",
            if cfg!(windows) { "{ pwd -W 2>/dev/null || pwd -P; }" } else { "pwd -P" },
            capture.0.to_string_lossy().replace('\'', "'\"'\"'")
        ),
        None => command,
    };
    // Keep the batch file alive until the foreground command finishes.
    let mut cmd_script = None;
    if cmd_shell && cwd_state.is_some() {
        use std::io::Write;
        let mut script = tempfile::Builder::new().suffix(".cmd").tempfile()?;
        script.write_all(command.as_bytes())?;
        cmd_script = Some(script);
    }
    // WSL and the sandbox never combine (refused above), so one slot keeps
    // whichever must outlive the process.
    let mut wsl_guard = (!placeholders.is_empty() || bridge.is_some()).then(|| {
        crate::services::wsl::Guard::holding((std::mem::take(&mut placeholders), bridge))
    });
    if let Some(settings) = &resolved.wsl {
        let (launched, guard) =
            crate::services::wsl::launch(settings, Path::new(&safe_cwd), Some(&command))
                .await?
                .command();
        cmd = launched;
        wsl_guard = Some(guard);
    }
    let _ = bash_process::OBSERVATION.try_with(|observer| {
        // A member started from a Git hook can inherit repository-local
        // overrides. Resolve Git against the pinned checkout in this child.
        for name in [
            "GIT_DIR", "GIT_COMMON_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE",
            "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_PREFIX", "GIT_NAMESPACE", "GIT_SHALLOW_FILE", "GIT_GRAFT_FILE",
            "GIT_QUARANTINE_PATH",
        ] {
            cmd.env_remove(name);
        }
        let scratch = observer.output_dir();
        let target = scratch.join("target");
        let paths = [
            ("CARGO_TARGET_DIR", target.as_path()),
            ("CARGO_BUILD_TARGET_DIR", target.as_path()),
            ("CARGO_BUILD_BUILD_DIR", target.as_path()),
            ("TEST_OUTPUT_DIR", scratch),
        ];
        #[cfg(windows)]
        if resolved.wsl.is_some() {
            // Ask WSL to translate these child-only Windows paths on import.
            let inherited = std::env::var("WSLENV").unwrap_or_default();
            let mut entries: Vec<_> = inherited
                .split(':')
                .filter(|entry| {
                    let name = entry.split('/').next().unwrap_or_default();
                    !name.is_empty() && !paths.iter().any(|(key, _)| name.eq_ignore_ascii_case(key))
                })
                .map(str::to_owned)
                .collect();
            entries.extend(paths.iter().map(|(name, _)| format!("{name}/p")));
            cmd.env("WSLENV", entries.join(":"));
        }
        cmd.envs(paths);
    });
    background_shell::export_session_id(&mut cmd, resolved.wsl.is_some());
    #[cfg(windows)]
    if resolved.wsl.is_some() {
        // The WSL launcher already contains the command and explicit distribution.
    } else if flag == "/C" {
        // cmd uses its own quoting rules; normal Windows argument escaping adds
        // literal backslashes before quotes in nested PowerShell file paths.
        let argument = cmd_script
            .as_ref()
            .map(|file| format!("\"{}\"", file.path().display()))
            .unwrap_or_else(|| command.clone());
        cmd.args(["/D", "/S", "/C"])
            .raw_arg(format!("\"{argument}\""));
    } else {
        // Without this, `failing | head` reports head's success.
        if pipeline_failure_flag(&flag, &shell_name, resolved.wsl.is_some()) {
            cmd.args(["-o", "pipefail"]);
        }
        if brush_role_arg.is_some() {
            cmd.args(["-o", brush_shell::no_match::REPORT]);
        }
        cmd.arg(&flag).arg(&command);
    }
    #[cfg(not(windows))]
    {
        if pipeline_failure_flag(&flag, &shell_name, resolved.wsl.is_some()) {
            cmd.args(["-o", "pipefail"]);
        }
        if brush_role_arg.is_some() {
            cmd.args(["-o", brush_shell::no_match::REPORT]);
        }
        cmd.arg(&flag).arg(&command);
    }
    cmd.current_dir(&safe_cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Background commands are named by their description, or the command.
    let description = input["description"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(&command)
        .to_owned();
    #[cfg(any(target_os = "linux", windows))]
    if let Some((rows, cols)) = pty_size {
        let result = pty_bash::start(cmd, rows, cols, &description, &command)?;
        return Ok(annotate(result));
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _ = pty_size;
    if detach {
        // A detached command outlives this call: its placeholders stay.
        if resolved.wsl.is_none() {
            std::mem::forget(wsl_guard.take());
        }
        let directory = crate::runtime::resolve_default_data_dir()?
            .join("tasks/detached-shells")
            .join(uuid::Uuid::new_v4().to_string());
        let mut result = bash_process::start_detached(cmd, &directory, display_shell)?;
        std::fs::write(directory.join("command.txt"), command.as_bytes())?;
        result["directory"] = serde_json::json!(directory);
        Ok(annotate(result))
    } else if background {
        if let Some(timeout_ms) = input
            .get("__monitor_timeout_ms")
            .and_then(serde_json::Value::as_u64)
        {
            let result = monitor::start_with_runtime_limit(
                cmd,
                &description,
                &command,
                std::time::Duration::from_millis(timeout_ms),
                input["max_runtime_ms"]
                    .as_u64()
                    .map(std::time::Duration::from_millis),
                wsl_guard,
            )?;
            return Ok(annotate(result));
        }
        let result = background_shell::start(
            cmd,
            input
                .get("timeout")
                .filter(|value| !value.is_null())
                .map(|_| timeout),
            display_shell,
            &description,
            &command,
            wsl_guard,
            interaction,
        )?;
        Ok(annotate(result))
    } else {
        // Ctrl+B can move it to the background while it runs.
        let filtered = input.get("__sandbox").filter(|policy| {
            policy["network_rules"].is_object() && input["dangerouslyDisableSandbox"] != true
        });
        let mark = filtered.map(sandbox::blocked_mark);
        let result = background_shell::run_foreground(
            cmd,
            timeout,
            display_shell,
            &description,
            &command,
            wsl_guard,
        )
        .await?;
        let mut result = annotate(result);
        if let Some(todos) = brush_todo::take_snapshot() {
            // Written here for a child that asked through the bridge.
            if result.get("task_id").is_none() {
                result["todo_snapshot"] = todos;
            }
        } else if let Some(file) = todo_receipt.filter(|_| result.get("task_id").is_none()) {
            let reader = std::io::BufReader::new(file);
            if let Ok(todos @ serde_json::Value::Array(_)) = serde_json::from_reader(reader) {
                result["todo_snapshot"] = todos;
            }
        }
        if let Some(policy) = sandbox_policy.filter(|_| input["dangerouslyDisableSandbox"] != true)
        {
            if let (Some(note), Some(object)) = (
                sandbox::protected_failure(policy, &result),
                result.as_object_mut(),
            ) {
                object.insert("sandbox_protected".into(), serde_json::json!(note));
            }
        }
        if let (Some(policy), Some(mark)) = (filtered, mark) {
            sandbox::annotate_blocked_hosts(policy, mark, &mut result);
        }
        let force_report_cwd = input["__report_cwd"].as_bool().unwrap_or(false);
        let command_succeeded = result["success"].as_bool().unwrap_or(false);
        if let (Some(state), Some(capture)) = (&cwd_state, &cwd_capture) {
            let moved = saved_cwd(&capture.0).filter(|dir| !dir.is_empty());
            let reset = moved
                .as_deref()
                .is_some_and(|dir| !is_path_allowed(Path::new(dir), cwd));
            if reset {
                if !defer_cwd_persist {
                    let _ = fs::remove_file(state);
                }
                if let Some(object) = result.as_object_mut() {
                    object.insert(
                        "note".into(),
                        serde_json::json!(format!("Shell cwd was reset to {cwd}")),
                    );
                    object.insert("cwd".into(), serde_json::json!(cwd));
                    object.insert("cwd_changed".into(), serde_json::json!(true));
                    if defer_cwd_persist {
                        object.insert(
                            "__cwd_commit".into(),
                            serde_json::json!({
                                "state": state.to_string_lossy(),
                                "reset": true,
                                "changed": true,
                                "success": command_succeeded,
                            }),
                        );
                    }
                }
            } else if let Some(moved) = moved {
                let moved_changed = !same_directory(&moved, &safe_cwd);
                let changed = report_initial || moved_changed;
                if !defer_cwd_persist {
                    if changed || !state.exists() {
                        // Atomically promote the per-call capture file so concurrent
                        // readers never observe a truncated state file.
                        if fs::rename(&capture.0, state).is_err() {
                            let _ = fs::write(state, format!("{moved}\n"));
                        }
                    }
                } else if moved_changed || !state.exists() {
                    if let Some(object) = result.as_object_mut() {
                        object.insert(
                            "__cwd_commit".into(),
                            serde_json::json!({
                                "state": state.to_string_lossy(),
                                "cwd": moved,
                                "reset": false,
                                "changed": moved_changed,
                                "success": command_succeeded,
                            }),
                        );
                    }
                }
                // The environment reminder already names the workspace root, so
                // an unchanged directory is only news when it is somewhere else.
                if (changed || force_report_cwd)
                    && (moved_changed || !same_directory(&moved, cwd))
                {
                    if let Some(object) = result.as_object_mut() {
                        object.insert("cwd".into(), serde_json::json!(moved));
                        if moved_changed {
                            object.insert("cwd_changed".into(), serde_json::json!(true));
                        }
                    }
                }
            } else if (report_initial || force_report_cwd)
                && result.as_object().is_some()
            {
                if let Some(object) = result.as_object_mut() {
                    if !same_directory(&safe_cwd, cwd) {
                        object.insert("cwd".into(), serde_json::json!(safe_cwd));
                    }
                    if defer_cwd_persist && !state.exists() {
                        object.insert(
                            "__cwd_commit".into(),
                            serde_json::json!({
                                "state": state.to_string_lossy(),
                                "cwd": safe_cwd,
                                "reset": false,
                                "changed": false,
                                "success": command_succeeded,
                            }),
                        );
                    }
                }
            }
        }
        annotate_shell_directory(&raw_command, &safe_cwd, cwd_state.is_some(), &mut result);
        Ok(result)
    }
}

/// Keep the launch directory distinct from the directory saved after `cd`.
fn annotate_shell_directory(
    raw_command: &str,
    safe_cwd: &str,
    has_cwd_state: bool,
    result: &mut serde_json::Value,
) {
    if result["success"] == false && result.get("no_failure").is_none() {
        result["start_cwd"] = serde_json::json!(safe_cwd);
    }
    if has_cwd_state && has_redundant_leading_cd(raw_command, safe_cwd) {
        if let Some(object) = result.as_object_mut() {
            object.insert(REDUNDANT_CD_FIELD.to_owned(), serde_json::json!(safe_cwd));
        }
    }
}

// Sync wrapper: delegates to tool_bash_async via block_on.
// Single source of truth — avoids duplicating shell/danger/error logic.
fn tool_bash(input: serde_json::Value, cwd: &str) -> Result<serde_json::Value> {
    let cwd = cwd.to_owned();
    sync_runtime::run(async move { tool_bash_async(input, &cwd).await })
}

pub fn find_git_bash() -> Option<String> {
    find_shell("bash")
}

#[cfg(any(windows, test))]
fn windows_powershell_candidates(
    shell: &str,
    system_root: Option<&std::ffi::OsStr>,
    program_files: Option<&std::ffi::OsStr>,
) -> Vec<PathBuf> {
    let native = system_root.map(|root| {
        PathBuf::from(root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe")
    });
    let modern = program_files.map(|root| {
        PathBuf::from(root)
            .join("PowerShell")
            .join("7")
            .join("pwsh.exe")
    });
    if shell == "pwsh" {
        modern.into_iter().chain(native).collect()
    } else {
        native.into_iter().chain(modern).collect()
    }
}

pub fn find_shell(shell_name: &str) -> Option<String> {
    if cfg!(windows) && matches!(shell_name, "bash" | "sh") {
        return shell_discovery::windows_git_shell(shell_name)
            .map(|path| path.to_string_lossy().into_owned());
    }
    #[cfg(windows)]
    if matches!(shell_name, "powershell" | "pwsh") {
        // PE lives on X:, and a Windows installation can use another drive.
        // Prefer the running OS over an offline installation's C:\Windows.
        let system_root = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR"));
        let program_files = std::env::var_os("ProgramFiles");
        let candidates = windows_powershell_candidates(
            shell_name,
            system_root.as_deref(),
            program_files.as_deref(),
        );
        if let Some(path) = candidates.into_iter().find(|path| path.is_file()) {
            return Some(path.to_string_lossy().into_owned());
        }
        return deepseek_code_foundation::executable::find_on_path(shell_name)
            .or_else(|| {
                (shell_name == "pwsh")
                    .then(|| deepseek_code_foundation::executable::find_on_path("powershell"))
                    .flatten()
            })
            .map(|path| path.to_string_lossy().into_owned());
    }
    let candidates = match (shell_name, cfg!(target_os = "windows")) {
        ("bash", true) => vec![
            r"C:\Program Files\Git\bin\bash.exe".to_string(),
            r"C:\Program Files (x86)\Git\bin\bash.exe".to_string(),
            r"C:\Git\bin\bash.exe".to_string(),
        ],
        ("bash", false) => vec![
            format!("{}/bin/bash", std::env::var("PREFIX").unwrap_or_default()),
            "/usr/local/bin/bash".to_string(),
            "/usr/bin/bash".to_string(),
            "/bin/bash".to_string(),
        ],
        ("zsh", true) => vec![
            r"C:\Program Files\Git\usr\bin\zsh.exe".to_string(),
            r"C:\msys64\usr\bin\zsh.exe".to_string(),
        ],
        ("zsh", false) => vec![
            "/usr/local/bin/zsh".to_string(),
            "/usr/bin/zsh".to_string(),
            "/bin/zsh".to_string(),
        ],
        ("fish", true) => vec![
            r"C:\Program Files\fish\bin\fish.exe".to_string(),
            r"C:\msys64\usr\bin\fish.exe".to_string(),
        ],
        ("fish", false) => vec![
            "/usr/local/bin/fish".to_string(),
            "/usr/bin/fish".to_string(),
            "/bin/fish".to_string(),
        ],
        ("powershell", true) => vec![
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
            r"C:\Program Files\PowerShell\7\pwsh.exe".to_string(),
        ],
        ("pwsh", true) => vec![
            r"C:\Program Files\PowerShell\7\pwsh.exe".to_string(),
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
        ],
        ("sh", false) => vec![
            // Termux keeps its tools under $PREFIX; Android itself has /system/bin/sh.
            format!("{}/bin/sh", std::env::var("PREFIX").unwrap_or_default()),
            "/system/bin/sh".to_string(),
            "/usr/local/bin/sh".to_string(),
            "/usr/bin/sh".to_string(),
            "/bin/sh".to_string(),
        ],
        _ => vec![],
    };

    for path in &candidates {
        if std::path::Path::new(path).exists() {
            return Some(path.clone());
        }
    }

    if !cfg!(target_os = "windows") && !crate::subprocess::off() {
        if let Ok(output) = std::process::Command::new("which").arg(shell_name).output() {
            let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !path.is_empty() && std::path::Path::new(&path).exists() {
                return Some(path);
            }
        }
    }

    None
}

fn tool_list_dir(input: serde_json::Value, _cwd: &str) -> Result<serde_json::Value> {
    let dir_path = input["path"]
        .as_str()
        .ok_or_else(|| anyhow!("path required"))?;

    let mut entries: Vec<serde_json::Value> = Vec::new();
    for entry in fs::read_dir(dir_path)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        entries.push(serde_json::json!({
            "name": entry.file_name().to_string_lossy(),
            "is_dir": metadata.is_dir(),
            "size": metadata.len()
        }));
    }

    Ok(serde_json::json!({ "entries": entries }))
}

/// Applies WebSearch allowed_domains/blocked_domains to `results`; a domain
/// also matches its subdomains.
pub fn filter_search_domains(result: &mut serde_json::Value, input: &serde_json::Value) {
    let list = |key: &str| -> Vec<String> {
        input[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d.as_str())
            .map(|d| {
                d.trim()
                    .trim_start_matches("*.")
                    .trim_start_matches('.')
                    .to_ascii_lowercase()
            })
            .filter(|d| !d.is_empty())
            .collect()
    };
    let (allowed, blocked) = (list("allowed_domains"), list("blocked_domains"));
    if allowed.is_empty() && blocked.is_empty() {
        return;
    }
    let matches =
        |host: &str, domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    if let Some(results) = result.get_mut("results").and_then(|r| r.as_array_mut()) {
        results.retain(|item| {
            let Some(host) = item["url"]
                .as_str()
                .and_then(|url| reqwest::Url::parse(url).ok())
                .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
            else {
                return allowed.is_empty();
            };
            (allowed.is_empty() || allowed.iter().any(|d| matches(&host, d)))
                && !blocked.iter().any(|d| matches(&host, d))
        });
    }
}

/// The model's WebFetch: the URL policy applies before any request is made.
fn model_fetch_input(mut input: serde_json::Value) -> Result<(serde_json::Value, bool)> {
    anyhow::ensure!(input.get("urls").is_none(), "WebFetch urls requires per-URL approval in a conversation; do not combine url and urls");
    let url = input["url"]
        .as_str()
        .ok_or_else(|| anyhow!("url required"))?;
    let target = web::model_url(url, path_scope::approved_local_fetch(url))?;
    let upgraded = reqwest::Url::parse(url)?.scheme() == "http";
    input["url"] = target.into();
    Ok((input, upgraded))
}
fn tool_web_fetch_blocking(input: serde_json::Value) -> Result<serde_json::Value> {
    let (input, upgraded) = model_fetch_input(input)?;
    web::fetch_blocking(input, upgraded)
}
async fn tool_web_fetch_async(input: serde_json::Value) -> Result<serde_json::Value> {
    execute_web_fetch_async(input, None).await
}
/// WebFetch with the configured transport proxy, settings, data root, and event channel.
pub(crate) async fn execute_web_fetch_async_with_settings(
    input: serde_json::Value,
    proxy: Option<&str>,
    settings: &crate::config::WebFetchSettings,
    data_root: Option<&Path>,
    event_tx: Option<tokio::sync::mpsc::Sender<crate::native_engine::tool_loop::EngineEvent>>,
) -> Result<serde_json::Value> {
    let (input, upgraded) = model_fetch_input(input)?;
    web::fetch_model_with_settings(input, proxy, settings, data_root, event_tx, upgraded).await
}
/// WebFetch with the configured transport proxy, after the same URL policy.
pub(crate) async fn execute_web_fetch_async(
    input: serde_json::Value,
    proxy: Option<&str>,
) -> Result<serde_json::Value> {
    let (input, upgraded) = model_fetch_input(input)?;
    web::fetch_model(input, proxy, upgraded).await
}
fn tool_web_search_blocking(_input: serde_json::Value) -> Result<serde_json::Value> {
    Err(anyhow!("WebSearch requires a conversation provider and its search settings. Start search from a conversation."))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ToolExecutionStatus {
    Running,
    Completed,
    Canceled,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolExecutionInfo {
    pub task_id: String,
    pub tool_name: String,
    pub status: ToolExecutionStatus,
    pub result: Option<serde_json::Value>,
    pub error: Option<String>,
}

pub struct ToolExecutionManager {
    executions: Arc<RwLock<HashMap<String, tokio::sync::oneshot::Sender<()>>>>,
}

impl ToolExecutionManager {
    pub fn new() -> Self {
        Self {
            executions: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub async fn execute_with_cancel(
        &self,
        task_id: String,
        tool_name: &str,
        input: serde_json::Value,
        cwd: &str,
    ) -> Result<serde_json::Value> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.executions.write().await.insert(task_id.clone(), tx);

        let result = tokio::select! {
            _ = rx => {
                Ok(serde_json::json!({
                    "error": "Tool execution canceled",
                    "is_error": true,
                    "canceled": true
                }))
            }
            res = execute_tool_async(tool_name, input, cwd) => res
        };

        self.executions.write().await.remove(&task_id);
        result
    }

    pub async fn cancel_execution(&self, task_id: &str) -> bool {
        if let Some(tx) = self.executions.write().await.remove(task_id) {
            let _ = tx.send(());
            true
        } else {
            false
        }
    }

    pub async fn is_running(&self, task_id: &str) -> bool {
        self.executions.read().await.contains_key(task_id)
    }

    pub async fn get_running_tasks(&self) -> Vec<String> {
        self.executions.read().await.keys().cloned().collect()
    }
}

async fn tool_web_search_async(input: serde_json::Value) -> Result<serde_json::Value> {
    tool_web_search_blocking(input)
}

pub(crate) async fn execute_public_web_search(
    input: serde_json::Value,
) -> Result<serde_json::Value> {
    web::search(input).await
}

#[cfg(test)]
mod directory_edit_regressions {
    use super::*;
    use serde_json::json;

    #[test]
    fn removed_git_tools_are_unknown_and_never_dispatched() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().to_str().unwrap();
        for name in [
            "git_status",
            "git_diff",
            "git_log",
            "git_add",
            "git_commit",
            "smart_project_scan",
        ] {
            let error = execute_tool(name, json!({"path":cwd}), cwd)
                .unwrap_err()
                .to_string();
            assert_eq!(error, format!("Unknown tool: {name}"));
            assert!(
                get_tool_definitions().iter().all(|tool| tool.name != name),
                "{name} must not be in the catalog"
            );
        }
    }

    #[test]
    fn git_commands_run_through_bash_after_the_native_tools_are_removed() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().to_str().unwrap();
        let result = execute_tool(
            "Bash",
            json!({"command":"git init -q && git status --porcelain"}),
            cwd,
        )
        .unwrap();
        assert_eq!(result["success"], true, "{result}");
        assert_eq!(result["exit_code"], 0, "{result}");
        // The old native tool is rejected instead of being routed to Git.
        assert!(execute_tool("git_status", json!({"path":cwd}), cwd).is_err());
    }

    #[tokio::test]
    async fn omitted_directory_uses_session_workspace() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("sentinel.txt"), "hello").unwrap();
        let cwd = root.path().to_str().unwrap();
        for input in [json!({}), json!({"path":"."}), json!({"path":null})] {
            let list = execute_tool("ListDir", input.clone(), cwd).unwrap();
            assert!(list["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["name"] == "sentinel.txt"));
        }
    }

    #[test]
    fn bash_schema_accepts_entry_timeouts_but_not_background_options() {
        let definition = get_tool_definitions()
            .into_iter()
            .find(|tool| tool.name == "Bash")
            .unwrap();
        let validator = jsonschema::validator_for(&definition.input_schema).unwrap();
        let mut args = json!({"commands":[{"command":"pwd"},{"command":"ls","timeout":180000}]});
        assert!(validator.is_valid(&args));
        args["timeout"] = json!(30000);
        assert!(validator.is_valid(&args));
        args["commands"][1]["timeout"] = json!(600001);
        assert!(!validator.is_valid(&args));
        args["commands"][1] = json!({"command":"ls","run_in_background":true});
        assert!(!validator.is_valid(&args));
    }

    #[test]
    fn edit_schema_requires_exactly_one_form_without_root_combinators() {
        let definition = get_tool_definitions()
            .into_iter()
            .find(|tool| tool.name == "Edit")
            .unwrap();
        let schema = &definition.input_schema;
        for keyword in ["oneOf", "anyOf", "allOf", "not"] {
            assert!(schema.get(keyword).is_none(), "{keyword}");
        }
        let validator = jsonschema::validator_for(schema).unwrap();
        let item = json!({"old_string":"a", "new_string":"", "replace_all":true});
        assert!(validator.is_valid(
            &json!({"file_path":"f", "old_string":"a", "new_string":"", "replace_all":false})
        ));
        assert!(validator.is_valid(&json!({"file_path":"f", "edits":[item]})));
        for input in [
            json!({"file_path":"f"}),
            json!({"file_path":"f", "old_string":"a"}),
            json!({"file_path":"f", "new_string":"b"}),
            json!({"file_path":"f", "old_string":"", "new_string":"b"}),
            json!({"file_path":"f", "old_string":"a", "new_string":null}),
            json!({"file_path":"f", "edits":[]}),
            json!({"file_path":"f", "edits":[{"old_string":"a"}]}),
            json!({"file_path":"f", "edits":[{"old_string":"", "new_string":"b"}]}),
            json!({"file_path":"f", "edits":[item], "replace_all":false}),
            json!({"file_path":"f", "edits":[item], "old_string":"a", "new_string":"b"}),
        ] {
            assert!(!validator.is_valid(&input), "{input}");
        }
    }

    #[test]
    fn edit_rejects_invalid_fields_without_writing_and_allows_explicit_deletion() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().to_str().unwrap();
        let path = root.path().join("f");
        fs::write(&path, "abb").unwrap();
        let item = json!({"old_string":"a", "new_string":""});
        for (mut input, expected) in [
            (json!({}), "edits"),
            (json!({"new_string":"b"}), "old_string"),
            (json!({"old_string":"a"}), r#""new_string":"""#),
            (json!({"old_string":"a", "new_string":null}), "new_string"),
            (json!({"old_string":"", "new_string":"a"}), "non-empty"),
            (
                json!({"old_string":"a", "new_string":"b", "replace_all":"false"}),
                "replace_all",
            ),
            (json!({"edits":[]}), "non-empty array"),
            (json!({"old_string":"a","new_string":"x","replaceAll":true}), "unknown field"),
            (json!({"edits":[item],"extra":false}), "unknown field"),
            (
                json!({"edits":[item,{"old_string":"bb","new_string":"b","},{":"old_string"}]}),
                "edits[1]: unknown field",
            ),
            (
                json!({"edits":[item], "replace_all":false}),
                "inside each item",
            ),
            (json!({"edits":[item], "new_string":""}), "not both"),
            (
                json!({"edits":[item, {"old_string":"b"}]}),
                "edits[1]: new_string",
            ),
        ] {
            input["file_path"] = json!("f");
            let message = tool_edit(input, cwd).unwrap_err().to_string();
            assert!(message.contains(expected), "{message}");
            assert_eq!(fs::read_to_string(&path).unwrap(), "abb");
        }
        let single = json!({"file_path":"f", "old_string":"a", "new_string":""});
        assert_eq!(tool_edit(single, cwd).unwrap()["replacements"], 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), "bb");
        let batch = json!({"file_path":"f", "edits":[{"old_string":"b", "new_string":"", "replace_all":true}]});
        assert_eq!(tool_edit(batch, cwd).unwrap()["replacements"], 2);
        assert_eq!(fs::read_to_string(path).unwrap(), "");
    }

    #[test]
    fn multi_edit_matches_lf_preserves_crlf_and_rolls_back_failure() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file.txt");
        fs::write(&path, "one\r\ntwo\r\n").unwrap();
        let input = json!({"file_path":"file.txt","edits":[{"old_string":"one\ntwo\n","new_string":"three\nfour\n"}]});
        assert_eq!(
            tool_multi_edit(input, root.path().to_str().unwrap()).unwrap()["success"],
            true
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "three\r\nfour\r\n");
        let input = json!({"file_path":"file.txt","edits":[{"old_string":"three","new_string":"changed"},{"old_string":"missing","new_string":"bad"}]});
        assert_eq!(
            tool_multi_edit(input, root.path().to_str().unwrap()).unwrap()["replacements"],
            0
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "three\r\nfour\r\n");
    }

    #[test]
    fn pipelines_report_earlier_failures_only_where_the_shell_supports_it() {
        assert!(pipeline_failure_flag("-c", "bash", false));
        assert!(pipeline_failure_flag("-c", "zsh", false));
        // dash, cmd and PowerShell have no -o pipefail, and WSL builds its own command line.
        assert!(!pipeline_failure_flag("-c", "sh", false));
        assert!(!pipeline_failure_flag("-Command", "powershell", false));
        assert!(!pipeline_failure_flag("/C", "cmd", false));
        assert!(!pipeline_failure_flag("-c", "bash", true));
    }

    #[tokio::test]
    async fn a_failing_upstream_is_not_hidden_by_a_later_reader() {
        crate::config::OrchestrationConfig::init_global().unwrap();
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().to_str().unwrap();
        let failed = execute_tool_async(
            "Bash",
            json!({"command":"false | head -1","shell":"bash"}),
            cwd,
        )
        .await
        .unwrap();
        assert_eq!(failed["success"], false, "{failed}");
        assert_ne!(failed["exit_code"], 0, "{failed}");

        let passed = execute_tool_async(
            "Bash",
            json!({"command":"printf 'a\\nb\\n' | head -1","shell":"bash"}),
            cwd,
        )
        .await
        .unwrap();
        assert_eq!(passed["success"], true, "{passed}");
        assert_eq!(passed["stdout"].as_str().unwrap().trim(), "a");
    }
}

#[cfg(test)]
mod screen_point_tests {
    use super::screen_point;
    use crate::native_engine::image_context::seen_size;

    #[test]
    fn points_in_a_reduced_screenshot_reach_the_same_spot_on_screen() {
        assert_eq!(seen_size(1440, 900), (1356, 847));
        let view = [seen_size(1440, 900), (1440, 900)];
        assert_eq!(screen_point(view, 0, 0).unwrap(), (0, 0));
        assert_eq!(screen_point(view, 853, 328).unwrap(), (906, 349));
        assert_eq!(screen_point(view, 1355, 846).unwrap(), (1439, 899));
        for (x, y) in [(1356, 0), (0, 847), (-1, 0)] {
            assert!(screen_point(view, x, y).is_err());
        }
        let same = [seen_size(1024, 768), (1024, 768)];
        assert_eq!(screen_point(same, 500, 767).unwrap(), (500, 767));
    }
}

#[cfg(test)]
mod retired_tool_tests {
    #[test]
    fn catalog_excludes_retired_memory_tools() {
        let names = super::get_tool_definitions()
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>();
        for retired in ["memory_search", "memory_ingest"] {
            assert!(!names.iter().any(|name| name == retired), "{retired}: {names:?}");
        }
    }
}

#[cfg(test)]
mod summary_tests {
    /// The loadable-tool listing shows `summary`; a missing one falls back to the
    /// whole description, so every advertised built-in must carry one.
    #[test]
    fn every_advertised_tool_carries_a_listing_summary() {
        let missing = crate::native_engine::tool_loop::builtin_tool_catalog()
            .into_iter()
            .filter(|tool| tool.summary.as_deref().is_none_or(|text| text.trim().is_empty()))
            .map(|tool| tool.name)
            .collect::<Vec<_>>();
        assert!(missing.is_empty(), "tools without a summary: {missing:?}");
    }
}

#[cfg(test)]
mod foreground_wait_guard_tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn live_shell(root: &Path, session: &str) -> String {
        let task = tasks::execute_for_shell_owner(
            "TaskCreate",
            json!({"subject":"live fixture","metadata":{"managed_shell":true}}),
            root,
            session,
        )
        .unwrap();
        let id = task["id"].as_str().unwrap().to_owned();
        tasks::execute_for_shell_owner(
            "TaskUpdate",
            json!({"id":id,"status":"running"}),
            root,
            session,
        )
        .unwrap();
        let directory = root.join("tasks/shell").join(session).join(&id);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("heartbeat"), b"alive").unwrap();
        id
    }

    fn test_shell() -> &'static str {
        if cfg!(windows) {
            "bash"
        } else {
            "sh"
        }
    }

    #[tokio::test]
    async fn live_managed_work_blocks_a_foreground_sleep_before_it_runs() {
        crate::config::OrchestrationConfig::init_global().unwrap();
        let root = tempfile::tempdir().unwrap();
        let data = root.path().to_path_buf();
        let session = uuid::Uuid::new_v4().to_string();
        let id = live_shell(&data, &session);
        let cwd = root.path().to_str().unwrap().to_owned();
        let started = Instant::now();
        let result = background_shell::scope(Some((data.clone(), session.clone())), async {
            execute_tool_async("Bash", json!({"command":"sleep 3; echo finished"}), &cwd)
                .await
                .unwrap()
        })
        .await;
        assert_eq!(result["blocked"], true, "{result}");
        assert_eq!(result["is_error"], true, "{result}");
        assert!(result["error"].as_str().unwrap().contains(&id), "{result}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the guard waited: {:?}",
            started.elapsed()
        );

        // An ordinary command and an explicit background run are not waits.
        let quick = background_shell::scope(Some((data.clone(), session.clone())), async {
            execute_tool_async(
                "Bash",
                json!({"command":"echo allowed","shell":test_shell()}),
                &cwd,
            )
            .await
            .unwrap()
        })
        .await;
        assert_eq!(quick["success"], true, "{quick}");
        let background = background_shell::scope(Some((data, session)), async {
            execute_tool_async(
                "Bash",
                json!({"command":"sleep 0.05; echo background","shell":test_shell(),"run_in_background":true}),
                &cwd,
            )
            .await
            .unwrap()
        })
        .await;
        assert!(background["task_id"].as_str().is_some(), "{background}");
        assert!(background.get("blocked").is_none(), "{background}");
    }

    #[tokio::test]
    async fn no_managed_work_leaves_a_short_sleep_allowed() {
        crate::config::OrchestrationConfig::init_global().unwrap();
        let root = tempfile::tempdir().unwrap();
        let data = root.path().to_path_buf();
        let session = uuid::Uuid::new_v4().to_string();
        let cwd = root.path().to_str().unwrap().to_owned();
        let result = background_shell::scope(Some((data, session)), async {
            execute_tool_async(
                "Bash",
                json!({"command":"sleep 0.05; echo free","shell":test_shell()}),
                &cwd,
            )
            .await
            .unwrap()
        })
        .await;
        assert_eq!(result["success"], true, "{result}");
        assert!(result.get("blocked").is_none(), "{result}");
    }
}
