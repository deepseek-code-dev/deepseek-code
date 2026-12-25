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
        Protocol::Gemini => return gemini_request(model, history, tools, effort, limit),
    }
    // Services refuse an empty tool list.
    if tools.is_empty() {
        body.as_object_mut().unwrap().remove("tools");
    }
    Ok(body)
}

fn gemini_request(
    model: &str,
    history: &[Value],
    tools: &[Value],
    effort: Option<&str>,
    limit: Option<u32>,
) -> Result<Value> {
    let mut contents: Vec<Value> = Vec::new();
    let mut calls: &[Value] = &[];
    let mut parts: &[Value] = &[];
    for message in history {
        match message["role"].as_str() {
            Some("user") => {
                contents.push(json!({"role":"user", "parts":[{"text":message["content"]}]}))
            }
            Some("assistant") => {
                parts = message["parts"]
                    .as_array()
                    .context("Missing Gemini history")?;
                calls = message["tool_calls"].as_array().map_or(&[], Vec::as_slice);
                contents.push(json!({"role":"model", "parts":parts}));
            }
            Some("tool") => {
                let id = &message["tool_call_id"];
                let call = calls
                    .iter()
                    .find(|call| call["id"] == *id)
                    .context("Gemini tool result has no matching call")?;
                let mut response = json!({"name":call["function"]["name"], "response":{"result":message["content"]}});
                // Send back only an ID that Gemini issued itself.
                if parts.iter().any(|part| part["functionCall"]["id"] == *id) {
                    response["id"] = id.clone();
                }
                let part = json!({"functionResponse":response});
                // The results of one reply belong in one message.
                match contents.last_mut() {
                    Some(last) if last["parts"][0].get("functionResponse").is_some() => last
                        ["parts"]
                        .as_array_mut()
                        .context("Invalid Gemini message")?
                        .push(part),
                    _ => contents.push(json!({"role":"user", "parts":[part]})),
                }
            }
            _ => bail!("Invalid Gemini message"),
        }
    }
    let declarations: Vec<_> = tools
        .iter()
        .map(|t| {
            let f = &t["function"];
            json!({"name":f["name"], "description":f["description"], "parametersJsonSchema":f["parameters"]})
        })
        .collect();
    let mut body = json!({"contents":contents, "tools":[{"functionDeclarations":declarations}], "generationConfig":{}});
    if tools.is_empty() {
        body.as_object_mut().unwrap().remove("tools");
    }
    if let Some(limit) = limit {
        body["generationConfig"]["maxOutputTokens"] = json!(limit);
    }
    if let Some(effort) = effort {
        body["generationConfig"]["thinkingConfig"] = if model.contains("gemini-2") {
            json!({"thinkingBudget":match effort {"none" => 0, "low" => 1024, "medium" => 8192, _ => 16384}})
        } else {
            json!({"thinkingLevel":match effort {"none" => "minimal", "low" | "medium" => effort, _ => "high"}})
        };
    }
    Ok(body)
}

fn gemini_choice(body: &Value) -> Result<(Value, Vec<Value>, String)> {
    ensure!(
        body["promptFeedback"]["blockReason"].is_null(),
        "Gemini blocked the prompt"
    );
    let candidate = &body["candidates"][0];
    ensure!(
        candidate["finishReason"] == "STOP",
        "Incomplete Gemini reply"
    );
    let parts = candidate["content"]["parts"]
        .as_array()
        .context("Missing Gemini content")?;
    let (mut calls, mut text) = (Vec::new(), String::new());
    for part in parts {
        if let Some(call) = part.get("functionCall") {
            let id = match call["id"].as_str() {
                Some(id) => id.to_owned(),
                None => format!("call_{}", calls.len()),
            };
            let args = match &call["args"] {
                Value::Null => json!({}),
                args => args.clone(),
            };
            calls.push(json!({"type":"function", "id":id, "function":{"name":call["name"], "arguments":args.to_string()}}));
        } else if let Some(piece) = part["text"].as_str() {
            if part["thought"] != true {
                text.push_str(piece);
            }
        } else {
            ensure!(
                part.get("thoughtSignature").is_some(),
                "Unsupported Gemini content"
            );
        }
    }
    // Thought signatures must return unchanged with the next request.
    let message = json!({"role":"assistant", "content":text, "parts":parts});
    Ok((message, calls, text))
}

/// The size of the request with its reply, or 0 when the service does not tell.
fn tokens(body: &Value) -> u64 {
    let usage = match &body["usageMetadata"] {
        Value::Null => &body["usage"],
        gemini => gemini,
    };
    let count = |name: &str| usage[name].as_u64();
    count("total_tokens")
        .or_else(|| count("totalTokenCount"))
        .unwrap_or_else(|| {
            [
                "prompt_tokens",
                "completion_tokens",
                "input_tokens",
                "cache_creation_input_tokens",
                "cache_read_input_tokens",
                "output_tokens",
            ]
            .into_iter()
            .filter_map(count)
            .sum()
        })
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
        let tokens = tokens(&body);
        let mut choice = body
            .get_mut("choices")
            .and_then(|v| v.get_mut(0))
            .map(Value::take)
            .context("No model choice")?;
        if let Some(fields) = choice.as_object_mut() {
            fields.insert("tokens".into(), json!(tokens));
        }
        return Ok(choice);
    }
    let mut calls = Vec::new();
    let mut text = String::new();
    let mut message = json!({"role":"assistant"});
    let body = match protocol {
        Protocol::Responses | Protocol::Codex => responses_body(bytes)?,
        _ => serde_json::from_slice(bytes).context("Invalid model JSON")?,
    };
    if protocol == Protocol::Anthropic {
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
    } else if protocol == Protocol::Gemini {
        (message, calls, text) = gemini_choice(&body)?;
    } else {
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
    Ok(json!({"message":message, "finish_reason":finish, "tokens":tokens(&body)}))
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
    fn gemini_replays_signed_parts_and_pairs_results() {
        let parts = json!([
            {"text":"plan","thought":true},
            {"functionCall":{"name":"Bash","args":{"command":"a"}},"thoughtSignature":"s"},
            {"functionCall":{"id":"given","name":"Bash","args":{"command":"b"}}}
        ]);
        let reply = |reason: &str| {
            json!({"candidates":[{"finishReason":reason,"content":{"parts":parts}}]}).to_string()
        };
        assert!(choice(Protocol::Gemini, reply("MAX_TOKENS").as_bytes()).is_err());
        let choice = choice(Protocol::Gemini, reply("STOP").as_bytes()).unwrap();
        assert_eq!(choice["finish_reason"], "tool_calls");
        assert_eq!(choice["message"]["content"], "");
        let result = |id: &str| json!({"role":"tool","tool_call_id":id,"content":id});
        let history = [
            json!({"role":"user","content":"hi"}),
            choice["message"].clone(),
            result("call_0"),
            result("given"),
        ];
        let send = |model, effort| {
            request(Protocol::Gemini, model, &history, &[], effort, Some(9)).unwrap()
        };
        let body = send("gemini-3-pro", Some("max"));
        assert_eq!(body["contents"].as_array().unwrap().len(), 3);
        assert_eq!(body["contents"][1], json!({"role":"model","parts":parts}));
        assert_eq!(
            body["contents"][2]["parts"],
            json!([
                {"functionResponse":{"name":"Bash","response":{"result":"call_0"}}},
                {"functionResponse":{"id":"given","name":"Bash","response":{"result":"given"}}}
            ])
        );
        assert_eq!(
            body["generationConfig"],
            json!({"maxOutputTokens":9,"thinkingConfig":{"thinkingLevel":"high"}})
        );
        assert_eq!(
            send("gemini-2.5-flash", Some("none"))["generationConfig"]["thinkingConfig"],
            json!({"thinkingBudget":0})
        );
    }

    #[test]
    fn every_protocol_reports_the_tokens_in_use() {
        for (usage, total) in [
            (
                json!({"usage":{"prompt_tokens":3,"completion_tokens":4,"total_tokens":7}}),
                7,
            ),
            (json!({"usage":{"input_tokens":3,"output_tokens":4}}), 7),
            (
                json!({"usage":{"input_tokens":1,"cache_read_input_tokens":5,"cache_creation_input_tokens":2,"output_tokens":4}}),
                12,
            ),
            (json!({"usageMetadata":{"totalTokenCount":9}}), 9),
            (json!({}), 0),
        ] {
            assert_eq!(tokens(&usage), total, "{usage}");
        }
        for protocol in [
            Protocol::Chat,
            Protocol::Responses,
            Protocol::Anthropic,
            Protocol::Gemini,
        ] {
            assert!(request(protocol, "m", &[], &[], None, None)
                .unwrap()
                .get("tools")
                .is_none());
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
