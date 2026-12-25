//! The turn loop. The host asks the person and shows progress.
use crate::context::Conversation;
use anyhow::{bail, ensure, Context, Result};
use deepseek_code_agent_core::{drive, ToolRegistry};
use deepseek_code_provider_client::Client;
use serde_json::{json, Value};
use std::ops::ControlFlow;
#[cfg(unix)]
use std::time::Duration;

/// The person ended the turn: a refused command or Ctrl+C.
#[derive(Debug)]
pub struct Stop(pub &'static str);

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Stop {}

pub trait Host {
    fn approve(&mut self, command: &str) -> Result<()>;
    /// Runs a model request or a command that can take a while.
    fn wait(&mut self, _label: &str, run: &dyn Fn() -> Result<Value>) -> Result<Value> {
        run()
    }
    /// What the model says before its tool calls.
    fn note(&mut self, _text: &str) {}
    fn finished(&mut self, _result: &Result<Value>) {}
    /// The context was compressed; sizes are in tokens and partly estimated.
    fn compacted(&mut self, _before: usize, _after: usize) {}
    /// Whether a failed call goes back to the model instead of ending the turn.
    fn continues_after_failure(&self) -> bool {
        false
    }
}

type Tool = fn(&Value, &mut dyn Host) -> Result<Value>;

fn run_bash(args: &Value, host: &mut dyn Host) -> Result<Value> {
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
    host.approve(command)?;
    #[cfg(unix)]
    return host.wait("Running", &|| {
        crate::bash::execute(command, Duration::from_secs(30))
    });
    #[cfg(not(unix))]
    bail!("dclite requires a Unix host with /bin/bash");
}

fn call(registry: &ToolRegistry<Tool>, call: &Value, host: &mut dyn Host) -> Result<Value> {
    let function = &call["function"];
    let name = function["name"].as_str().context("Missing tool name")?;
    let tool = registry.get(name).context("Unregistered tool")?;
    let args = serde_json::from_str(
        function["arguments"]
            .as_str()
            .context("Missing arguments")?,
    )?;
    tool(&args, host)
}

/// Text next to tool calls: a string, Anthropic blocks or Responses items.
pub fn spoken(message: &Value) -> String {
    if let Some(text) = message["content"].as_str() {
        return text.trim().to_owned();
    }
    let blocks = message["content"].as_array().into_iter().flatten();
    let items = message["output"].as_array().into_iter().flatten();
    blocks
        .chain(items.flat_map(|item| item["content"].as_array().into_iter().flatten()))
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

/// Answers `prompt`. Whatever happens, every tool call kept in `talk` has
/// its result, so the conversation can go on.
pub fn turn(
    model: &Client,
    talk: &mut Conversation,
    prompt: String,
    host: &mut dyn Host,
    limit: usize,
) -> Result<String> {
    let mut registry = ToolRegistry::<Tool>::default();
    ensure!(registry.register("Bash", run_bash), "Duplicate tool");
    let tools: Vec<_> = registry
        .iter()
        .map(|(name, _)| {
            json!({
                "type":"function", "function": {"name":name,
                    "description":"Run one Bash command. No persistent shell. Timeout 30 seconds.",
                    "parameters":{"type":"object", "properties":{"command":{"type":"string"}},
                        "required":["command"], "additionalProperties":false}}
            })
        })
        .collect();
    talk.messages.push(json!({"role":"user", "content":prompt}));
    let (tools, registry) = (&tools, &registry);
    let result = futures_executor::block_on(drive(
        0,
        Some(limit),
        (talk, host),
        |round, (talk, host)| async move {
            talk.fit(model, host)?;
            let request = talk.request();
            let mut choice = host.wait("Thinking", &|| model.chat(&request, tools))?;
            let reported = choice["tokens"].as_u64().unwrap_or(0) as usize;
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
                let text = message["content"]
                    .as_str()
                    .context("Missing final text")?
                    .to_owned();
                talk.reply(message, reported);
                return Ok::<_, anyhow::Error>(ControlFlow::Break(text));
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
            // Check them all first: a call that ran must not lose its result.
            for call in calls {
                let id = call["id"].as_str().context("Missing call ID")?;
                ensure!(!id.is_empty() && call["type"] == "function", "Invalid call");
            }
            host.note(&spoken(&message));
            let mut outputs = Vec::new();
            let mut stopped = None;
            for item in calls {
                let output = if stopped.is_some() {
                    json!({"error":"Not run: the user ended the turn"})
                } else {
                    let result = call(registry, item, host);
                    host.finished(&result);
                    match result {
                        Ok(output) => output,
                        Err(error) if !host.continues_after_failure() => return Err(error),
                        Err(error) => {
                            let output = json!({"error":error.to_string()});
                            stopped = error.is::<Stop>().then_some(error);
                            output
                        }
                    }
                };
                outputs.push(
                    json!({"role":"tool", "tool_call_id":item["id"], "content":output.to_string()}),
                );
            }
            // Preserve provider fields such as reasoning_content on the assistant turn.
            talk.reply(message, reported);
            talk.messages.extend(outputs);
            match stopped {
                Some(error) => Err(error),
                None => Ok(ControlFlow::Continue((talk, host))),
            }
        },
    ))?;
    match result {
        ControlFlow::Break(answer) => Ok(answer),
        ControlFlow::Continue(_) => bail!("Model request limit reached"),
    }
}
