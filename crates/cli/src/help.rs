use anyhow::{Context, Result};
use clap::CommandFactory;
pub fn show(topic: Option<&str>, commands: &[String]) -> Result<()> {
    if let Some(topic) = topic {
        let content=match topic {
            "requests"=>"dcl requests SESSION lists model requests and their HTTP or WebSocket transport under DATA_DIR/diagnostics/request-records/SESSION. WebSocket records keep the full logical request; see .meta.json for incremental sends and payload bytes. Request bodies share their repeated parts in requests.sqlite; dcl requests SESSION --show NUMBER prints one exactly as it was sent. A streamed answer that completed is saved as one .response.json; an interrupted, failed or unfamiliar stream stays in .sse.txt. settings.json requestRecording.keepStream keeps every stream as received. For Responses (including Codex), /config responses-transport auto tries WebSocket and falls back to HTTP when unsupported; use http to force HTTP. DEEPSEEK_CODE_RESPONSES_TRANSPORT overrides settings.json responsesTransport (auto|http). Recording is off by default. --record-requests overrides DEEPSEEK_CODE_RECORD_REQUESTS (1/true or 0/false), then settings.json requestRecording.enabled; otherwise --full-access/--yolo enables recording. Explicit env/config false disables that automatic enablement. Bodies and responses are unredacted; authentication headers are omitted. Session records expire after 14 days of inactivity.",
            "memory"=>"config memory shows independent prompt switches. Use config memory <global|project|team|session|profile|deploy|repositories> <on|off>, or config set memory.<scope>_enabled true|false. Deployment memory shares data/memory/deploy/MEMORY.md across projects; only its path is included until requested. The repositories switch controls the index of local Git repositories that dc-repos and /repos read. Turning a switch off omits that scope from prompts without deleting files. For profile and deploy it also disables managed file access. memory import FILE --preview previews an archive; import FILE backs up before writing. memory dream preserves source memories. Configure memory dream-config and run services start auto-dream for scheduled consolidation.",
            "plugins"|"plugin"=>"plugin install SOURCE validates a JSON bundle without running code. plugin search QUERY --registry URL reads an operator catalog. plugin run ID COMMAND --input '{}' --yes executes Node.js/Python with your OS permissions. plugin disable ID also revokes running commands. PluginRun model calls use normal tool permissions.",
            "mcp"=>"mcp import-legacy SETTINGS_JSON --preview checks old MCP definitions; omit --preview to back up and atomically import without launching servers. Conflicting names fail the whole import. Relative working directories must be made absolute first. mcp hosts lists existing live owners. mcp restart NAME --host ID sends a request to that owner and waits for acknowledgement. No Desktop or Bridge is required. Without a running owner restart fails; multiple owners require --host.",
            "voice"=>"dcl voice-config local [--model tinyasr|whisper|qwen3-asr|qwen3-asr-1.7b] [--language auto|zh|en] installs TinyASR (~75 MB), Whisper Small (~190 MB), Qwen3-ASR (~925 MB) or Qwen3-ASR 1.7B (~1.6 GB, most accurate). Either Qwen3-ASR also writes the final text of calls. Omitting --model keeps the configured local engine. Offline recognition needs no API key. Use dcl voice --file recording.wav (16-bit PCM) or dcl voice --push-to-talk. Only --send forwards the text to the coding model. For remote transcription use dcl voice-config URL --model MODEL --credential ENV_NAME.",
            "team-sync"=>"team-sync serve runs the independent team server; TEAM_SERVER_TOKENS supplies the token-to-team map. team-sync auth TEAM --endpoint URL configures a client. team-sync sync exchanges explicitly shared memories; conflicts require resolve. Personal memory and provider credentials are not shared.",
            "magic-docs"=>"magic-docs check FILE registers a project Markdown file beginning with # MAGIC DOC: Title. update ID --context TEXT generates a preview. apply PREVIEW_ID --yes validates permissions and unchanged source before writing. auto ID --enabled opts into automatic updates; start runs the foreground host.",
            "agents"=>"agents list shows built-in and custom definitions. agents import-legacy FILE --id CUSTOM_ID --preview previews old schema/tool mapping; omit --preview to back up and import. Old model/source/base_dir remain provenance; execution uses the selected host model and project. agents import FILE loads {id,description,system_prompt,tools}. agent --agent-type plan --prompt TASK uses the shared engine and tool permissions. The tools list restricts an agent; null inherits host tools.",
            "services"=>"services start team-sync or auto-dream runs in the foreground. services stop NAME signals the actual host across processes. magic-docs start runs its project host. No daemon survives CLI shutdown.",
            "learning"=>"learning configure --enabled opts into metadata-only observations. learning status lists patterns; feedback ID RATING supplies review. learning accept ID installs a reviewed skill in the shared data directory.",
            "performance"=>"performance configure --enabled --provider ID --model ID validates a lightweight model. Use --auto-route for a new CLI conversation; explicit provider/model and resumed sessions are never rerouted.",
            "project"=>"project preview NAME --parent DIR --template rust shows all files without writing. project create uses the same options. Custom template commands require --allow-commands. Existing directories are never overwritten.",
            "remote"|"ssh"=>"remote REQUEST_JSON performs one HTTP request; non-GET/HEAD methods require --yes. ssh CONFIG_JSON OPERATION_JSON uses OpenSSH keys/agent and strict known-host verification; execution/transfers require --yes. Ctrl+C cancels the request.",
            "cron"=>"cron create SCHEDULE PROMPT stores a UTC recurring text-generation task. cron host --provider ID --model ID runs the foreground host; cron stop stops the actual owner across processes. Creating a schedule alone does not run it. Scheduled generations cannot execute tools. Use cron list/get to read durable results.",
            "update"=>"update --url URL checks a publisher-provided JSON manifest using semantic versions. HTTP errors are reported as errors. stress-test -c 4 -i 10 measures real local HTTP response-header latency; it is not a model benchmark.",
            _=>anyhow::bail!("Unknown topic. Available: requests, memory, plugins, mcp, voice, team-sync, magic-docs, agents, services, learning, performance, project, remote, ssh, cron, update"),
        };
        println!("{content}");
        return Ok(());
    }
    // The full Clap tree is large. Building it inside the management future can
    // exhaust Windows' small main-thread stack; keep this synchronous work on
    // a separately bounded stack, without changing command parsing or errors.
    let commands = commands.to_vec();
    std::thread::Builder::new()
        .name("cli-help".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || -> Result<()> {
            let mut command = crate::args::Cli::command();
            for name in &commands {
                command = command.find_subcommand(name)
                    .with_context(|| format!("Unknown command {name}"))?.clone();
            }
            command.print_long_help().map_err(crate::terminal_output::stdout_error)?;
            println!();
            Ok(())
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Help rendering thread failed"))?
}
