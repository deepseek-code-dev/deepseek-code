//! Normalize one provider stream attempt into chat-compatible chunks.
use anyhow::{bail, Context, Result};
use deepseek_code_foundation::request_usage;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub mod tool_json;

pub enum SseEvent {
    Data(Value),
    Done,
}

/// Consume one complete data event, skipping comments and leaving an incomplete
/// frame in the buffer so the caller can decide whether retrying is safe.
pub fn next_sse(pending: &mut Vec<u8>) -> Result<Option<SseEvent>> {
    while let Some((end, separator)) = frame_end(pending) {
        let frame =
            std::str::from_utf8(&pending[..end]).context("Provider returned invalid UTF-8")?;
        let data = frame
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|v| v.strip_prefix(' ').unwrap_or(v))
            .collect::<Vec<_>>()
            .join("\n");
        pending.drain(..end + separator);
        if data.is_empty() {
            continue;
        }
        if data == "[DONE]" {
            return Ok(Some(SseEvent::Done));
        }
        let value = serde_json::from_str(&data).context("Invalid provider SSE JSON")?;
        return Ok(Some(SseEvent::Data(value)));
    }
    Ok(None)
}

fn frame_end(bytes: &[u8]) -> Option<(usize, usize)> {
    (0..bytes.len()).find_map(|i| {
        if bytes[i..].starts_with(b"\r\n\r\n") {
            Some((i, 4))
        } else if bytes[i..].starts_with(b"\n\n") {
            Some((i, 2))
        } else {
            None
        }
    })
}

/// Responses keeps encrypted reasoning private until the final output array.
/// Losing it before completion discards only this attempt's decoder state.
/// Do not relax the raw-stream guard for consumers that expose these events.
pub fn responses_metadata(event: &Value) -> bool {
    if !event["error"].is_null() || event["response_content_started"] == true {
        return false;
    }
    match event["type"].as_str() {
        Some("codex.rate_limits" | "codex.response.metadata") => true,
        Some("response.output_item.added" | "response.output_item.done") => {
            let item = &event["item"];
            item["type"] == "reasoning"
                && ["summary", "content"].iter().all(|key| {
                    item[*key].is_null() || item[*key].as_array().is_some_and(Vec::is_empty)
                })
                && (item["encrypted_content"].is_null() || item["encrypted_content"].is_string())
        }
        _ => false,
    }
}

/// A nested provider error or a top-level error event.
pub fn chat_error(value: &Value) -> Option<&Value> {
    if !value["error"].is_null() {
        return Some(&value["error"]);
    }
    (value["type"] == "error").then_some(value)
}

/// A failure event for callers that classify remote errors. Never log its body.
#[derive(thiserror::Error)]
#[error("Provider request failed")]
pub struct ResponseFailed(pub Value);

impl std::fmt::Debug for ResponseFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ResponseFailed")
    }
}

#[derive(Default)]
pub struct State {
    finished: bool,
    blocks: BTreeMap<usize, Value>,
    arguments: BTreeMap<usize, String>,
    items: Vec<Value>,
    usage: Value,
    raw_usage: Value,
    id: Value,
    model: Value,
    finish: Option<String>,
    tool_index: usize,
    tool_ids: BTreeSet<String>,
    responses_tool: ResponsesTool,
    /// Argument parts received for each Responses output item.
    argument_deltas: BTreeMap<u64, usize>,
    guard: tool_json::Guard,
}

/// Only unfinished local functions can be discarded before dispatch. Once a
/// hosted tool or finished arguments appear, later deltas cannot undo that.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum ResponsesTool {
    #[default]
    None,
    PendingFunction,
    Protected,
}

/// No provider sends this much of a tool's arguments in one streamed part.
const UNSTREAMED_ARGUMENTS: usize = 200;

fn chunk(delta: Value) -> Value {
    json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]})
}
fn append(value: &mut Value, field: &str, text: &Value) {
    let mut s = value[field].as_str().unwrap_or_default().to_owned();
    s.push_str(text.as_str().unwrap_or_default());
    value[field] = json!(s);
}

impl State {
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Latch a transport-level `[DONE]` marker independently of protocol events.
    pub fn mark_finished(&mut self) {
        self.finished = true;
    }

    pub fn complete(&self, api: &str) -> Option<Value> {
        (api == "bedrock-converse-stream")
            .then(|| self.end(api, json!(self.blocks.values().collect::<Vec<_>>())))
    }
    fn tool(&mut self, id: Value, name: Value, arguments: String) -> Value {
        if let Some(id) = id.as_str() {
            self.tool_ids.insert(id.to_owned());
        }
        let value = chunk(
            json!({"tool_calls":[{"index":self.tool_index,"id":id,"type":"function","function":{"name":name,"arguments":arguments}}]}),
        );
        self.tool_index += 1;
        value
    }
    fn report(&mut self, api: &str, update: &Value) {
        request_usage::merge_report(&mut self.raw_usage, update);
        self.usage = request_usage::RequestTokens::chat_event(api, &self.raw_usage);
    }
    fn end(&self, api: &str, items: Value) -> Value {
        let mut value = chunk(json!({}));
        value["choices"][0]["finish_reason"] =
            json!(self.finish.as_deref().unwrap_or(if self.tool_index > 0 {
                "tool_calls"
            } else {
                "stop"
            }));
        value["id"] = self.id.clone();
        value["model"] = self.model.clone();
        value["usage"] = self.usage.clone();
        value["provider_content"] = json!({"api":api,"items":items});
        value
    }
    pub fn convert(&mut self, api: &str, mut event: Value) -> Result<Vec<Value>> {
        if chat_error(&event).is_some() {
            return Err(ResponseFailed(event).into());
        }
        if api == "openai-completions" {
            if let Some(choices) = event["choices"].as_array_mut() {
                for choice in choices {
                    if let Some(parts) = choice["delta"]["content"].as_array() {
                        let text = parts
                            .iter()
                            .filter_map(|p| p["text"].as_str())
                            .collect::<String>();
                        let thinking = parts
                            .iter()
                            .filter_map(|p| p["thinking"].as_array())
                            .flatten()
                            .filter_map(|p| p["text"].as_str())
                            .collect::<String>();
                        choice["delta"]["content"] = json!(text);
                        if !thinking.is_empty() {
                            choice["delta"]["reasoning_content"] = json!(thinking);
                        }
                    }
                }
            }
            if event["choices"]
                .as_array()
                .is_some_and(|choices| choices.iter().any(|c| c["finish_reason"].is_string()))
            {
                self.finished = true;
            }
            return Ok(vec![event]);
        }
        if api == "openai-responses" {
            self.guard.responses(&event)?;
            return self.responses(event);
        }
        if api == "bedrock-converse-stream" {
            return self.bedrock(event);
        }
        if api == "google-generative-ai" {
            return self.google(event);
        }
        let mut out = Vec::new();
        let index = event["index"].as_u64().unwrap_or_default() as usize;
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                self.id = event["message"]["id"].clone();
                self.model = event["message"]["model"].clone();
                self.report(api, &event["message"]["usage"]);
                out.push(chunk(json!({"role":"assistant"})));
            }
            "content_block_start" => {
                self.blocks.insert(index, event["content_block"].clone());
                match event["content_block"]["type"].as_str() {
                    Some("text") => {
                        out.push(chunk(json!({"content":event["content_block"]["text"]})))
                    }
                    Some("thinking") => out.push(chunk(
                        json!({"reasoning_content":event["content_block"]["thinking"]}),
                    )),
                    Some("tool_use") => {
                        self.arguments.insert(index, String::new());
                        let mut c = chunk(json!({}));
                        c["response_content_started"] = json!(true);
                        out.push(c);
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let delta = &event["delta"];
                let block = self
                    .blocks
                    .get_mut(&index)
                    .context("Anthropic delta has no content block")?;
                match delta["type"].as_str() {
                    Some("text_delta") => {
                        append(block, "text", &delta["text"]);
                        out.push(chunk(json!({"content":delta["text"]})));
                    }
                    Some("thinking_delta") => {
                        append(block, "thinking", &delta["thinking"]);
                        out.push(chunk(json!({"reasoning_content":delta["thinking"]})));
                    }
                    Some("signature_delta") => append(block, "signature", &delta["signature"]),
                    Some("input_json_delta") => {
                        let part = delta["partial_json"].as_str().unwrap_or_default();
                        self.guard.delta(index as u64, part)?;
                        self.arguments.entry(index).or_default().push_str(part);
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(args) = self.arguments.remove(&index) {
                    let block = self
                        .blocks
                        .get_mut(&index)
                        .context("Anthropic tool has no content block")?;
                    if !args.is_empty() {
                        block["input"] = serde_json::from_str(&args)
                            .context("Invalid streamed Anthropic tool arguments")?;
                    }
                    let (id, name, args) = (
                        block["id"].clone(),
                        block["name"].clone(),
                        block["input"].to_string(),
                    );
                    out.push(self.tool(id, name, args));
                }
            }
            "message_delta" => {
                if let Some(u) = event.get("usage") {
                    self.report(api, u);
                }
                self.finish = event["delta"]["stop_reason"].as_str().map(|r| {
                    match r {
                        "tool_use" => "tool_calls",
                        "max_tokens" => "length",
                        "end_turn" | "stop_sequence" => "stop",
                        other => other,
                    }
                    .to_owned()
                });
            }
            "message_stop" => {
                if !self.arguments.is_empty() {
                    bail!("Anthropic stream ended with incomplete tool arguments");
                }
                self.finished = true;
                out.push(self.end(api, json!(self.blocks.values().collect::<Vec<_>>())));
            }
            _ => {}
        }
        Ok(out)
    }

    fn mark_responses_tool(&mut self, tool: ResponsesTool, out: &mut Vec<Value>) {
        if self.responses_tool == tool || self.responses_tool == ResponsesTool::Protected {
            return;
        }
        let mut marker = chunk(json!({}));
        if self.responses_tool == ResponsesTool::None {
            marker["response_content_started"] = json!(true);
        }
        marker["response_function_pending"] = json!(tool == ResponsesTool::PendingFunction);
        self.responses_tool = tool;
        out.push(marker);
    }

    fn responses(&mut self, event: Value) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        let output = event["output_index"].as_u64().unwrap_or(0);
        let item = &event["item"];
        match event["type"].as_str().unwrap_or_default() {
            "response.created" => {
                self.id = event["response"]["id"].clone();
                self.model = event["response"]["model"].clone();
            }
            "response.output_text.delta" => out.push(chunk(json!({"content":event["delta"]}))),
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                out.push(chunk(json!({"reasoning_content":event["delta"]})))
            }
            // Some proxies omit the added item and start with argument deltas.
            "response.function_call_arguments.delta" => {
                *self.argument_deltas.entry(output).or_default() += 1;
                self.mark_responses_tool(ResponsesTool::PendingFunction, &mut out);
            }
            "response.output_item.added" if item["type"] == "function_call" => {
                let tool = if item["status"].is_null() || item["status"] == "in_progress" {
                    ResponsesTool::PendingFunction
                } else {
                    ResponsesTool::Protected
                };
                self.mark_responses_tool(tool, &mut out);
            }
            "response.function_call_arguments.done" => {
                self.mark_responses_tool(ResponsesTool::Protected, &mut out);
            }
            "response.output_item.added" | "response.output_item.done"
                if item["type"] != "function_call"
                    && item["type"].as_str().is_some_and(|t| t.ends_with("_call")) =>
            {
                self.mark_responses_tool(ResponsesTool::Protected, &mut out);
            }
            "response.output_item.done" => {
                if item["type"] == "function_call" {
                    self.responses_tool = ResponsesTool::Protected;
                    let arguments = item["arguments"]
                        .as_str()
                        .context("Responses tool call has no arguments")?
                        .to_owned();
                    let parts = self.argument_deltas.remove(&output).unwrap_or(0);
                    let unstreamed = parts < 2 && arguments.len() >= UNSTREAMED_ARGUMENTS;
                    let mut call =
                        self.tool(item["call_id"].clone(), item["name"].clone(), arguments);
                    if unstreamed {
                        call["unstreamed_arguments"] = json!(true);
                    }
                    out.push(call);
                }
            }
            "response.failed" | "response.completed" | "response.incomplete" => {
                let response = &event["response"];
                if event["type"] == "response.failed" || response["status"] == "failed" {
                    return Err(ResponseFailed(event).into());
                }
                if let Some(items) = response["output"].as_array() {
                    for item in items.iter().filter(|i| i["type"] == "function_call") {
                        let id = item["call_id"]
                            .as_str()
                            .context("Responses output call has no call ID")?;
                        if !self.tool_ids.contains(id) {
                            out.push(
                                self.tool(
                                    item["call_id"].clone(),
                                    item["name"].clone(),
                                    item["arguments"]
                                        .as_str()
                                        .context("Responses output call has no arguments")?
                                        .to_string(),
                                ),
                            );
                        }
                    }
                }
                self.id = response["id"].clone();
                self.model = response["model"].clone();
                let u = &response["usage"];
                self.report("openai-responses", u);
                if event["type"] == "response.incomplete" {
                    self.finish = Some(
                        if response["incomplete_details"]["reason"] == "max_output_tokens" {
                            "length"
                        } else {
                            "content_filter"
                        }
                        .into(),
                    );
                }
                self.finished = true;
                out.push(self.end("openai-responses", response["output"].clone()));
            }
            _ => {}
        }
        Ok(out)
    }

    fn google(&mut self, event: Value) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        if !event["promptFeedback"]["blockReason"].is_null() {
            bail!(
                "Gemini blocked prompt: {}",
                event["promptFeedback"]["blockReason"]
            );
        }
        if let Some(candidates) = event["candidates"].as_array() {
            for candidate in candidates.iter().take(1) {
                if let Some(parts) = candidate["content"]["parts"].as_array() {
                    for part in parts {
                        if let Some(text) = part["text"].as_str() {
                            out.push(chunk(if part["thought"] == true {
                                json!({"reasoning_content":text})
                            } else {
                                json!({"content":text})
                            }));
                        }
                        let mut part = part.clone();
                        if part.get("functionCall").is_some() {
                            let call = &mut part["functionCall"];
                            if !call["id"].is_string() {
                                call["id"] = json!(format!("call_{}", uuid::Uuid::new_v4()));
                            }
                            out.push(self.tool(
                                call["id"].clone(),
                                call["name"].clone(),
                                call["args"].to_string(),
                            ));
                        }
                        self.items.push(part);
                    }
                }
                if let Some(reason) = candidate["finishReason"].as_str() {
                    self.finish = Some(
                        match reason {
                            "STOP" if self.tool_index > 0 => "tool_calls",
                            "STOP" => "stop",
                            "MAX_TOKENS" => "length",
                            _ => "content_filter",
                        }
                        .into(),
                    );
                    self.finished = true;
                }
            }
        }
        if let Some(u) = event.get("usageMetadata") {
            self.report("google-generative-ai", u);
            self.usage["completion_tokens_details"] =
                json!({"reasoning_tokens": u["thoughtsTokenCount"]});
            if let Some(total) = u.get("totalTokenCount") {
                self.usage["total_tokens"] = total.clone();
            }
        }
        if self.finished {
            self.id = event["responseId"].clone();
            self.model = event["modelVersion"].clone();
            out.push(self.end("google-generative-ai", json!(self.items)));
        }
        Ok(out)
    }

    fn bedrock(&mut self, event: Value) -> Result<Vec<Value>> {
        let payload = &event["payload"];
        let index = payload["contentBlockIndex"].as_u64().unwrap_or_default() as usize;
        let mut out = Vec::new();
        match event["type"].as_str().unwrap_or_default() {
            "messageStart" => out.push(chunk(json!({"role":"assistant"}))),
            "contentBlockStart" => {
                if let Some(tool) = payload["start"].get("toolUse") {
                    self.blocks.insert(index, json!({"toolUse":tool}));
                    self.arguments.insert(index, String::new());
                    let mut c = chunk(json!({}));
                    c["response_content_started"] = json!(true);
                    out.push(c);
                }
            }
            "contentBlockDelta" => {
                let delta = &payload["delta"];
                let block = self.blocks.entry(index).or_insert_with(|| json!({}));
                if delta["text"].is_string() {
                    append(block, "text", &delta["text"]);
                    out.push(chunk(json!({"content":delta["text"]})));
                }
                if delta["toolUse"]["input"].is_string() {
                    self.arguments
                        .entry(index)
                        .or_default()
                        .push_str(delta["toolUse"]["input"].as_str().unwrap());
                }
                if let Some(reason) = delta.get("reasoningContent") {
                    if block["reasoningContent"].is_null() {
                        block["reasoningContent"] = json!({"reasoningText":{}});
                    }
                    if reason["text"].is_string() {
                        append(
                            &mut block["reasoningContent"]["reasoningText"],
                            "text",
                            &reason["text"],
                        );
                        out.push(chunk(json!({"reasoning_content":reason["text"]})));
                    }
                    if reason["signature"].is_string() {
                        append(
                            &mut block["reasoningContent"]["reasoningText"],
                            "signature",
                            &reason["signature"],
                        );
                    }
                    if let Some(redacted) = reason.get("redactedContent") {
                        block["reasoningContent"] = json!({"redactedContent":redacted});
                    }
                }
            }
            "contentBlockStop" => {
                if let Some(args) = self.arguments.remove(&index) {
                    let tool = &mut self
                        .blocks
                        .get_mut(&index)
                        .context("Bedrock tool has no start event")?["toolUse"];
                    tool["input"] =
                        serde_json::from_str(if args.is_empty() { "{}" } else { &args })?;
                    let id = tool["toolUseId"].clone();
                    let name = tool["name"].clone();
                    let args = tool["input"].to_string();
                    out.push(self.tool(id, name, args));
                }
            }
            "messageStop" => {
                if !self.arguments.is_empty() {
                    bail!("Bedrock stream ended with incomplete tool arguments");
                }
                self.finish = Some(
                    match payload["stopReason"].as_str().unwrap_or_default() {
                        "end_turn" | "stop_sequence" => "stop",
                        "tool_use" => "tool_calls",
                        "max_tokens" => "length",
                        "guardrail_intervened" | "content_filtered" => "content_filter",
                        other => bail!("Bedrock stopped with {other}"),
                    }
                    .into(),
                );
                self.finished = true;
            }
            "metadata" => {
                let usage = &payload["usage"];
                self.report("bedrock-converse-stream", usage);
            }
            kind if kind.ends_with("Exception") => {
                bail!("Bedrock stream exception {kind}: {}", payload["message"])
            }
            _ => {}
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_pending_function_cannot_override_a_protected_tool() -> Result<()> {
        let api = "openai-responses";
        let delta = json!({"type":"response.function_call_arguments.delta","delta":"{"});
        let mut state = State::default();
        let first = state.convert(api, delta.clone())?;
        assert_eq!(first[0]["response_content_started"], true);
        assert_eq!(first[0]["response_function_pending"], true);
        assert!(state.convert(api, delta.clone())?.is_empty());
        let hosted = json!({"type":"response.output_item.added","item":{"type":"web_search_call"}});
        let guard = state.convert(api, hosted)?;
        assert!(guard[0].get("response_content_started").is_none());
        assert_eq!(guard[0]["response_function_pending"], false);
        assert!(state.convert(api, delta)?.is_empty());
        Ok(())
    }

    #[test]
    fn sse_keeps_partial_events_and_distinguishes_done() -> Result<()> {
        let mut pending = b": ping\n\ndata: {\r\ndata: \"id\":42}\r\n\r".to_vec();
        assert!(next_sse(&mut pending)?.is_none());
        pending.extend_from_slice(b"\ndata: [DONE]\n\n");
        let Some(SseEvent::Data(event)) = next_sse(&mut pending)? else {
            panic!("expected one JSON event");
        };
        assert_eq!(event, json!({"id":42}));
        assert!(matches!(next_sse(&mut pending)?, Some(SseEvent::Done)));
        assert!(pending.is_empty());
        Ok(())
    }

    #[test]
    fn provider_failures_retain_the_event_without_printing_it() {
        let event = json!({"type":"error", "error":{"message":"private body"}});
        let error = State::default()
            .convert("openai-completions", event.clone())
            .unwrap_err();
        assert_eq!(error.downcast_ref::<ResponseFailed>().unwrap().0, event);
        assert!(!format!("{error:?} {error}").contains("private body"));
    }
}
