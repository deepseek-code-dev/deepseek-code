//! Keep protocol-native assistant blocks for the next tool round. The agent
//! sees the same choice/call shape regardless of the transport.
use super::http::Protocol;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

pub(super) fn request(
    protocol: Protocol,
    model: &str,
    history: &[Value],
    tools: &[Value],
    effort: Option<&str>,
    limit: Option<u32>,
) -> Result<Value> {
    let mut body = json!({"model":model,"stream":false});
    match protocol {
        Protocol::Chat => {
            body["messages"] = json!(history);
            body["tools"] = json!(tools);
            if let Some(effort) = effort {
                body["reasoning_effort"] = json!(effort);
            }
        }
        Protocol::Responses | Protocol::Codex => {
            let mut input = Vec::new();
            for message in history {
                match message["role"].as_str() {
                    Some("user") => input.push(message.clone()),
                    Some("assistant") => input.extend_from_slice(message["output"].as_array().context("Missing Responses history")?),
                    Some("tool") => input.push(json!({"type":"function_call_output", "call_id":message["tool_call_id"], "output":message["content"]})),
                    _ => bail!("Invalid Responses message"),
                }
            }
            body["input"] = Value::Array(input);
            body["store"] = json!(false);
            body["include"] = json!(["reasoning.encrypted_content"]);
            body["tools"] = tools
                .iter()
                .map(|t| {
                    let mut function = t["function"].clone();
                    function["type"] = json!("function");
                    function
                })
                .collect();
            if protocol == Protocol::Codex {
                body["stream"] = json!(true);
                body["instructions"] = json!("");
            } else if let Some(limit) = limit {
                body["max_output_tokens"] = json!(limit);
            }
            if let Some(effort) = effort {
                body["reasoning"] = json!({"effort":effort});
            }
        }
        Protocol::Anthropic => {
            let mut messages = Vec::new();
            let mut results = Vec::new();
            for message in history {
                if message["role"] == "tool" {
                    results.push(json!({"type":"tool_result", "tool_use_id":message["tool_call_id"], "content":message["content"]}));
                    continue;
                }
                if !results.is_empty() {
                    messages.push(json!({"role":"user", "content":results}));
                    results.clear();
                }
                messages.push(json!({"role":message["role"], "content":message["content"]}));
            }
            if !results.is_empty() {
                messages.push(json!({"role":"user", "content":results}));
            }
            body["messages"] = Value::Array(messages);
            body["max_tokens"] = json!(limit.unwrap_or(4096));
            body["tools"] = tools.iter().map(|t| {
                let f = &t["function"];
                json!({"name":f["name"], "description":f["description"], "input_schema":f["parameters"]})
            }).collect();
        }
    }
    Ok(body)
}

fn responses_body(bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes)?.trim_start();
    if text.starts_with('{') {
        return Ok(serde_json::from_str(text)?);
    }
    // Some OpenAI-compatible gateways send the final output only in item.done.
    // Never execute an item before the stream confirms the whole response.
    let mut items = Vec::new();
    for line in text.lines() {
        let Some(data) = line.strip_prefix("data:").map(str::trim) else {
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        let mut event: Value = serde_json::from_str(data).context("Invalid Responses event")?;
        match event["type"].as_str() {
            Some("response.output_item.done") => items.push(event["item"].take()),
            Some("response.completed") => {
                let mut response = event["response"].take();
                ensure!(response.is_object(), "Missing completed response");
                if response["output"].as_array().is_none_or(Vec::is_empty) {
                    response["output"] = Value::Array(items);
                }
                return Ok(response);
            }
            Some("error" | "response.failed" | "response.incomplete") => {
                bail!("Responses request failed or incomplete")
            }
            _ => {}
        }
    }
    bail!("Incomplete Responses stream")
}

pub(super) fn choice(protocol: Protocol, bytes: &[u8]) -> Result<Value> {
    if protocol == Protocol::Chat {
        let mut body: Value = serde_json::from_slice(bytes).context("Invalid model JSON")?;
        return body
            .get_mut("choices")
            .and_then(|v| v.get_mut(0))
            .map(Value::take)
            .context("No model choice");
    }
    let mut calls = Vec::new();
    let mut text = String::new();
    let mut message = json!({"role":"assistant"});
    if protocol == Protocol::Anthropic {
        let body: Value = serde_json::from_slice(bytes)?;
        ensure!(
            body["role"] == "assistant"
                && matches!(
                    body["stop_reason"].as_str(),
                    Some("end_turn" | "tool_use" | "stop_sequence")
                ),
            "Incomplete Anthropic reply"
        );
        for block in body["content"]
            .as_array()
            .context("Missing Anthropic content")?
        {
            match block["type"].as_str() {
                Some("text") => text.push_str(block["text"].as_str().context("Invalid text block")?),
                Some("tool_use") => calls.push(json!({"type":"function","id":block["id"],"function":{"name":block["name"],"arguments":block["input"].to_string()}})),
                Some("thinking" | "redacted_thinking") => {}
                _ => bail!("Unsupported Anthropic content block"),
            }
        }
        ensure!(
            (body["stop_reason"] == "tool_use") != calls.is_empty(),
            "Inconsistent Anthropic tool calls"
        );
        message["content"] = body["content"].clone();
    } else {
        let body = responses_body(bytes)?;
        ensure!(
            body["status"] == "completed" && body["error"].is_null(),
            "Incomplete Responses reply"
        );
        let mut replay = Vec::new();
        for item in body["output"]
            .as_array()
            .context("Missing Responses output")?
        {
            ensure!(
                item["status"].is_null() || item["status"] == "completed",
                "Incomplete Responses item"
            );
            match item["type"].as_str() {
                Some("function_call") => {
                    calls.push(json!({"type":"function", "id":item["call_id"], "function":{"name":item["name"],"arguments":item["arguments"]}}));
                    replay.push(json!({"type":"function_call", "call_id":item["call_id"], "name":item["name"], "arguments":item["arguments"]}));
                }
                Some("message") => {
                    for part in item["content"]
                        .as_array()
                        .context("Missing response content")?
                    {
                        match part["type"].as_str() {
                            Some("output_text") => {
                                text.push_str(part["text"].as_str().context("Invalid text")?)
                            }
                            Some("refusal") => bail!("Model declined the request"),
                            _ => bail!("Unsupported response content"),
                        }
                    }
                    replay.push(json!({"role":"assistant", "content":item["content"]}));
                }
                Some("reasoning") => {
                    if item["encrypted_content"].is_string() {
                        replay.push(item.clone());
                    }
                }
                _ => bail!("Unsupported Responses output item"),
            }
        }
        message["output"] = Value::Array(replay);
    }
    let finish = if calls.is_empty() {
        ensure!(!text.is_empty(), "Missing final text");
        message["content"] = Value::String(text);
        "stop"
    } else {
        message["tool_calls"] = Value::Array(calls);
        "tool_calls"
    };
    Ok(json!({"message":message,"finish_reason":finish}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_responses_never_yield_an_executable_choice() {
        let event = r#"data: {"type":"response.output_item.done","item":{"type":"function_call","name":"Bash","call_id":"c","arguments":"{}"}}"#;
        for tail in [
            "",
            "data: [DONE]",
            r#"data: {"type":"response.failed"}"#,
            r#"data: {"type":"response.completed","response":{"status":"incomplete"}}"#,
        ] {
            assert!(choice(Protocol::Codex, format!("{event}\n\n{tail}").as_bytes()).is_err());
        }
    }

    #[test]
    fn truncated_or_inconsistent_messages_never_execute() {
        for reason in ["end_turn", "max_tokens"] {
            let message = json!({"role":"assistant","stop_reason":reason,"content":[{"type":"tool_use","id":"c","name":"Bash","input":{}}]});
            assert!(choice(Protocol::Anthropic, message.to_string().as_bytes()).is_err());
        }
    }
}
