//! One prompt, one in-memory conversation. No Desktop, database or plugin discovery.
use anyhow::{bail, ensure, Context, Result};
use deepseek_code_agent_core::{drive, ToolRegistry};
use deepseek_code_provider_client::Client;
use deepseek_code_provider_config::{Catalog, Overrides};
use serde_json::{json, Value};
use std::env;
use std::io::{self, IsTerminal, Write};
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::time::Duration;

#[cfg(unix)]
mod bash;

const HELP: &str = "dclite [--data-dir DIR] [--provider ID] [--model [PROVIDER::]MODEL]
       [--allow-command 'exact Bash command'] -p 'prompt'
Read config/config.json under DEEPSEEK_CODE_DATA_DIR or ~/.deepseek-code.
Overrides: DC_PROVIDER, DC_MODEL, DC_BASE_URL (or DC_URL), DC_API_KEY.
Bash runs as the current user, without a sandbox. Its output goes to the model.
Each command requires terminal confirmation, or one exact, one-use approval.";

fn client(root: Option<PathBuf>, provider: Option<&str>, model: Option<&str>) -> Result<Client> {
    let root = root
        .or_else(|| {
            env::var_os("DEEPSEEK_CODE_DATA_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| env::home_dir().map(|dir| dir.join(".deepseek-code")))
        .context("Cannot determine home directory; pass --data-dir")?;
    let mut catalog = Catalog::read(&root)?;
    let default = catalog.default_provider_id.as_deref().or_else(|| {
        catalog
            .providers
            .iter()
            .find(|p| p.is_default)
            .map(|p| p.id.as_str())
    });
    let request =
        Overrides::from_env().select(provider, model, catalog.model.as_deref(), default)?;
    let (i, j) = request.bind(&mut catalog.providers)?;
    let p = &catalog.providers[i];
    let m = &p.models[j];
    let api = match m.api.as_deref() {
        Some(api) if !api.is_empty() => api,
        _ => match p.provider_type.as_str() {
            "openai" => "openai-completions",
            "anthropic" => "anthropic-messages",
            _ => bail!("Provider requires a protocol not available in dclite"),
        },
    };
    ensure!(
        !p.base_url.trim().is_empty(),
        "Set DC_BASE_URL for a provider without an explicit base URL"
    );
    let mut client = Client::new(
        &p.base_url,
        m.id.clone(),
        p.api_key.clone().unwrap_or_default(),
        api,
        p.settings.get("builtinId").and_then(Value::as_str),
        request.base_url.is_none(),
    )?;
    client.effort = m.wire_effort(catalog.effort.as_deref());
    client.max_tokens = m.max_tokens;
    Ok(client)
}

struct Approval(Option<String>);

impl Approval {
    fn authorize(&mut self, command: &str) -> Result<()> {
        if let Some(allowed) = self.0.take() {
            ensure!(allowed == command, "Bash command does not match approval");
            return Ok(());
        }
        ensure!(
            io::stdin().is_terminal() && io::stderr().is_terminal(),
            "Bash denied: no interactive terminal or matching one-use approval"
        );
        eprint!("Run Bash {command:?} and send its output to the model? [y/N] ");
        io::stderr().flush()?;
        let mut reply = String::new();
        io::stdin().read_line(&mut reply)?;
        ensure!(reply.trim().eq_ignore_ascii_case("y"), "Bash denied");
        Ok(())
    }
}

type Tool = fn(&Value, &mut Approval) -> Result<Value>;

fn run_bash(args: &Value, approval: &mut Approval) -> Result<Value> {
    let command = args["command"]
        .as_str()
        .context("Expected a Bash command")?;
    ensure!(
        args.as_object().is_some_and(|v| v.len() == 1)
            && !command.trim().is_empty()
            && !command.contains('\0')
            && command.len() <= 8192,
        "Invalid Bash arguments"
    );
    approval.authorize(command)?;
    #[cfg(unix)]
    return bash::execute(command, Duration::from_secs(30));
    #[cfg(not(unix))]
    bail!("dclite requires a Unix host with /bin/bash");
}

fn run(model: Client, prompt: String, approval: Approval) -> Result<String> {
    let mut registry = ToolRegistry::<Tool>::default();
    ensure!(registry.register("Bash", run_bash), "Duplicate tool");
    let tools: Vec<_> = registry.iter().map(|(name, _)| json!({
        "type":"function", "function": {"name":name,
            "description":"Run one confirmed Bash command. No persistent shell. Timeout 30 seconds.",
            "parameters":{"type":"object", "properties":{"command":{"type":"string"}},
                "required":["command"], "additionalProperties":false}}
    })).collect();
    let messages = vec![json!({"role":"user", "content":prompt})];
    let model = &model;
    let tools = &tools;
    let registry = &registry;
    let result = futures_executor::block_on(drive(
        0,
        Some(8),
        (messages, approval),
        |round, (mut history, mut approval)| async move {
            let mut choice = model.chat(&history, tools)?;
            let message = choice
                .get_mut("message")
                .context("Missing assistant reply")?
                .take();
            ensure!(message["role"] == "assistant", "Missing assistant reply");
            if choice["finish_reason"] == "stop" {
                ensure!(
                    message["tool_calls"].is_null() || message["tool_calls"] == json!([]),
                    "Unexpected tool calls in final reply"
                );
                let text = message["content"].as_str().context("Missing final text")?;
                return Ok::<_, anyhow::Error>(ControlFlow::Break(text.to_owned()));
            }
            ensure!(
                choice["finish_reason"] == "tool_calls",
                "Incomplete or unsupported model reply"
            );
            ensure!(
                round.can_continue,
                "Model request limit reached before tool execution"
            );
            let calls = message["tool_calls"]
                .as_array()
                .context("Missing tool calls")?;
            ensure!(
                (1..=4).contains(&calls.len()),
                "Expected one to four tool calls"
            );
            let mut outputs = Vec::new();
            for call in calls {
                let id = call["id"].as_str().context("Missing call ID")?;
                ensure!(!id.is_empty() && call["type"] == "function", "Invalid call");
                let function = &call["function"];
                let name = function["name"].as_str().context("Missing tool name")?;
                let tool = registry.get(name).context("Unregistered tool")?;
                let args = serde_json::from_str(
                    function["arguments"]
                        .as_str()
                        .context("Missing arguments")?,
                )?;
                let output = tool(&args, &mut approval)?;
                outputs
                    .push(json!({"role":"tool", "tool_call_id":id, "content":output.to_string()}));
            }
            // Preserve provider fields such as reasoning_content on the assistant turn.
            history.push(message);
            history.extend(outputs);
            Ok(ControlFlow::Continue((history, approval)))
        },
    ))?;
    match result {
        ControlFlow::Break(answer) => Ok(answer),
        ControlFlow::Continue(_) => bail!("Model request limit reached"),
    }
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let mut allow = None;
    let mut prompt = None;
    let mut root = None;
    let mut provider = None;
    let mut model = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            "--version" => {
                println!("{} {}", env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--allow-command" if allow.is_none() => allow = Some(args.next().context(HELP)?),
            "--data-dir" if root.is_none() => {
                root = Some(PathBuf::from(args.next().context(HELP)?))
            }
            "--provider" if provider.is_none() => provider = Some(args.next().context(HELP)?),
            "--model" | "-m" if model.is_none() => model = Some(args.next().context(HELP)?),
            "-p" if prompt.is_none() => prompt = Some(args.next().context(HELP)?),
            _ => bail!(HELP),
        }
    }
    let prompt = prompt.filter(|s| !s.trim().is_empty()).context(HELP)?;
    let answer = run(
        client(root, provider.as_deref(), model.as_deref())?,
        prompt,
        Approval(allow),
    )?;
    println!(
        "{}",
        answer.replace(|c: char| c.is_control() && c != '\n' && c != '\t', "")
    );
    Ok(())
}
