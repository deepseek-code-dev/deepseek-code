//! Turns a recorded event stream into the one JSON response it stands for.
//!
//! The protocol is told from the events themselves, since a gateway may answer in
//! another one than its settings say. Anything unfamiliar returns `None`, and the
//! caller keeps the original stream: a record must never lose what it cannot read.
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub(super) struct Merged {
    pub response: Value,
    pub events: usize,
    /// Events beside the response, such as the rate limits a WebSocket sends.
    pub others: Vec<Value>,
    /// Fields left out because they only repeat the request, which is recorded too.
    pub echoes: Vec<&'static str>,
}

/// What the Responses API returns of its own request. In an agent the tools are
/// nearly all of the response's size.
const ECHOES: [&str; 2] = ["instructions", "tools"];

fn drop_echoes(response: &mut Value) -> Vec<&'static str> {
    let Some(fields) = response.as_object_mut() else {
        return Vec::new();
    };
    ECHOES
        .into_iter()
        .filter(|name| {
            let repeats = fields.get(*name).is_some_and(|value| {
                value.as_str().is_some_and(|text| !text.is_empty())
                    || value.as_array().is_some_and(|list| !list.is_empty())
            });
            repeats && fields.remove(*name).is_some()
        })
        .collect()
}

pub(super) fn merge(stream: &[u8]) -> Option<Merged> {
    let events = events(std::str::from_utf8(stream).ok()?)?;
    let count = events.len();
    let has = |test: fn(&Value) -> bool| events.iter().any(test);
    let mut echoes = Vec::new();
    let (response, others) = if has(|event| kind(event).starts_with("response.")) {
        let (mut response, others) = responses(events)?;
        echoes = drop_echoes(&mut response);
        (response, others)
    } else if has(|event| kind(event) == "message_start") {
        (anthropic(events)?, Vec::new())
    } else if has(|event| event["choices"].is_array()) {
        (chat(events)?, Vec::new())
    } else if has(|event| gemini_body(event)["candidates"].is_array()) {
        (gemini(events)?, Vec::new())
    } else {
        return None;
    };
    Some(Merged {
        response,
        events: count,
        others,
        echoes,
    })
}

fn kind(event: &Value) -> &str {
    event["type"].as_str().unwrap_or_default()
}

fn events(text: &str) -> Option<Vec<Value>> {
    let mut events = Vec::new();
    let mut data = String::new();
    for line in text.lines().chain([""]) {
        if line.is_empty() {
            let event = std::mem::take(&mut data);
            if !event.is_empty() && event.trim() != "[DONE]" {
                let event: Value = serde_json::from_str(&event).ok()?;
                events.push(event.is_object().then_some(event)?);
            }
        } else if let Some(part) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(part.strip_prefix(' ').unwrap_or(part));
        } else if !["event:", "id:", "retry:", ":"]
            .iter()
            .any(|field| line.starts_with(field))
        {
            return None;
        }
    }
    Some(events)
}

/// The last event carries the whole response. Some servers leave its `output`
/// empty; each finished item then comes from its own event.
fn responses(events: Vec<Value>) -> Option<(Value, Vec<Value>)> {
    let mut items = BTreeMap::new();
    let mut response = None;
    let mut others = Vec::new();
    for mut event in events {
        match kind(&event) {
            "response.completed" if response.is_none() => response = Some(event["response"].take()),
            "response.completed" | "response.failed" | "response.incomplete" | "error" => {
                return None
            }
            "response.output_item.done" => {
                items.insert(event["output_index"].as_u64()?, event["item"].take());
            }
            name if name.starts_with("response.") => {}
            _ => others.push(event),
        }
    }
    let mut response = response.filter(Value::is_object)?;
    if response["output"].as_array().is_none_or(Vec::is_empty) && !items.is_empty() {
        response["output"] = items.into_values().collect();
    }
    Some((response, others))
}

fn chat(events: Vec<Value>) -> Option<Value> {
    let mut whole = Map::new();
    let mut choices: BTreeMap<u64, Map<String, Value>> = BTreeMap::new();
    for event in events {
        let Value::Object(event) = event else {
            return None;
        };
        for (key, value) in event {
            match (key.as_str(), value) {
                ("error", value) if !value.is_null() => return None,
                ("choices", Value::Array(list)) => {
                    for choice in list {
                        let index = choice["index"].as_u64().unwrap_or(0);
                        chat_choice(choices.entry(index).or_default(), choice)?;
                    }
                }
                // The identity of the response comes with every chunk.
                ("id" | "created" | "model" | "object", value) => {
                    whole.entry(key).or_insert(value);
                }
                (_, Value::Null) => {
                    whole.entry(key).or_insert(Value::Null);
                }
                (_, value) => {
                    whole.insert(key, value);
                }
            }
        }
    }
    whole.insert("object".into(), json!("chat.completion"));
    let choices = choices.into_iter().map(|(index, mut choice)| {
        choice.insert("index".into(), json!(index));
        Value::Object(choice)
    });
    whole.insert("choices".into(), choices.collect());
    Some(Value::Object(whole))
}

fn chat_choice(whole: &mut Map<String, Value>, choice: Value) -> Option<()> {
    let Value::Object(choice) = choice else {
        return None;
    };
    for (key, value) in choice {
        match (key.as_str(), value) {
            ("delta", Value::Object(delta)) => {
                let message = whole
                    .entry("message")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()?;
                for (key, value) in delta {
                    chat_delta(message, key, value)?;
                }
            }
            ("logprobs", Value::Object(logprobs)) => {
                let known = whole.entry("logprobs").or_insert(Value::Null);
                if known.is_null() {
                    *known = json!({});
                }
                for (key, value) in logprobs {
                    add(known.as_object_mut()?, key, value)?;
                }
            }
            (_, Value::Null) => {
                whole.entry(key).or_insert(Value::Null);
            }
            (_, value) => {
                whole.insert(key, value);
            }
        }
    }
    Some(())
}

fn chat_delta(message: &mut Map<String, Value>, key: String, value: Value) -> Option<()> {
    match (key.as_str(), value) {
        ("content" | "reasoning_content" | "reasoning" | "refusal", Value::String(text)) => {
            append(message, &key, &text)
        }
        ("function_call", Value::Object(function)) => {
            let known = message.entry(key).or_insert_with(|| json!({}));
            chat_function(known.as_object_mut()?, function)
        }
        ("tool_calls", Value::Array(calls)) => {
            let known = message
                .entry(key)
                .or_insert_with(|| json!([]))
                .as_array_mut()?;
            for call in calls {
                chat_tool_call(known, call)?;
            }
            Some(())
        }
        (_, value) => add(message, key, value),
    }
}

fn chat_tool_call(calls: &mut Vec<Value>, call: Value) -> Option<()> {
    let Value::Object(call) = call else {
        return None;
    };
    // Calls can arrive interleaved. Without an index only a new ID starts one.
    let place = match call.get("index").and_then(Value::as_u64) {
        Some(index) => calls.iter().position(|known| known["index"] == index),
        None if call.get("id").and_then(Value::as_str).is_some_and(|id| !id.is_empty()) => {
            calls.iter().position(|known| known["id"] == call["id"])
        }
        None => Some(calls.len().checked_sub(1)?),
    };
    let place = place.unwrap_or_else(|| {
        calls.push(json!({}));
        calls.len() - 1
    });
    let known = calls[place].as_object_mut()?;
    for (key, value) in call {
        match (key.as_str(), value) {
            ("function", Value::Object(function)) => {
                let target = known.entry(key).or_insert_with(|| json!({}));
                chat_function(target.as_object_mut()?, function)?;
            }
            (_, value) => add(known, key, value)?,
        }
    }
    Some(())
}

fn chat_function(known: &mut Map<String, Value>, function: Map<String, Value>) -> Option<()> {
    for (key, value) in function {
        match (key.as_str(), value) {
            ("arguments", Value::String(text)) => append(known, "arguments", &text)?,
            (_, value) => add(known, key, value)?,
        }
    }
    Some(())
}

fn append(target: &mut Map<String, Value>, key: &str, text: &str) -> Option<()> {
    match target.get_mut(key) {
        Some(Value::String(known)) => known.push_str(text),
        None | Some(Value::Null) => {
            target.insert(key.to_owned(), json!(text));
        }
        Some(_) => return None,
    }
    Some(())
}

/// Adds a field whose meaning is not known: lists grow, a repeated value is the
/// same one. Two different values could be parts or a replacement, so give up.
fn add(target: &mut Map<String, Value>, key: String, value: Value) -> Option<()> {
    let empty = |value: &Value| value.is_null() || value == "";
    match target.get_mut(&key) {
        Some(Value::Array(known)) => match value {
            Value::Array(more) => known.extend(more),
            Value::Null => {}
            _ => return None,
        },
        Some(known) if !empty(known) => {
            if !empty(&value) && *known != value {
                return None;
            }
        }
        _ => {
            target.insert(key, value);
        }
    }
    Some(())
}

fn anthropic(events: Vec<Value>) -> Option<Value> {
    let mut message = Value::Null;
    let mut blocks: BTreeMap<u64, (Map<String, Value>, String)> = BTreeMap::new();
    for mut event in events {
        match kind(&event) {
            "message_start" if message.is_null() => message = event["message"].take(),
            "content_block_start" => {
                let Value::Object(block) = event["content_block"].take() else {
                    return None;
                };
                let index = event["index"].as_u64()?;
                if blocks.insert(index, (block, String::new())).is_some() {
                    return None;
                }
            }
            "content_block_delta" => {
                let (block, input) = blocks.get_mut(&event["index"].as_u64()?)?;
                let delta = &mut event["delta"];
                let field = match kind(delta) {
                    "text_delta" => "text",
                    "thinking_delta" => "thinking",
                    "signature_delta" => "signature",
                    "input_json_delta" => {
                        input.push_str(delta["partial_json"].as_str()?);
                        continue;
                    }
                    "citations_delta" => {
                        let citation = json!([delta["citation"].take()]);
                        add(block, "citations".into(), citation)?;
                        continue;
                    }
                    _ => return None,
                };
                append(block, field, delta[field].as_str()?)?;
            }
            "message_delta" => {
                let Value::Object(event) = event else {
                    return None;
                };
                let whole = message.as_object_mut()?;
                for (key, value) in event {
                    match (key.as_str(), value) {
                        ("type", _) => {}
                        ("delta", Value::Object(delta)) => whole.extend(delta),
                        // Counts are totals, so a later one replaces an earlier one.
                        ("usage", Value::Object(usage)) => match whole.get_mut("usage") {
                            Some(Value::Object(known)) => {
                                known.extend(usage.into_iter().filter(|(_, count)| !count.is_null()))
                            }
                            _ => {
                                whole.insert(key, Value::Object(usage));
                            }
                        },
                        (_, value) => {
                            whole.insert(key, value);
                        }
                    }
                }
            }
            "content_block_stop" | "message_stop" | "ping" => {}
            _ => return None,
        }
    }
    let content = blocks.into_values().map(|(mut block, input)| {
        if !input.is_empty() {
            block.insert("input".into(), serde_json::from_str(&input).ok()?);
        }
        Some(Value::Object(block))
    });
    let content = content.collect::<Option<Vec<_>>>()?;
    message.as_object_mut()?.insert("content".into(), json!(content));
    Some(message)
}

/// Code Assist wraps each chunk in `response`.
fn gemini_body(event: &Value) -> &Value {
    event.get("response").unwrap_or(event)
}

fn gemini(events: Vec<Value>) -> Option<Value> {
    let mut whole = Map::new();
    let mut candidates: BTreeMap<u64, Map<String, Value>> = BTreeMap::new();
    for mut event in events {
        let chunk = match event.get_mut("response") {
            Some(chunk) => chunk.take(),
            None => event,
        };
        let Value::Object(chunk) = chunk else {
            return None;
        };
        for (key, value) in chunk {
            match (key.as_str(), value) {
                ("error", _) => return None,
                ("candidates", Value::Array(list)) => {
                    for candidate in list {
                        let index = candidate["index"].as_u64().unwrap_or(0);
                        gemini_candidate(candidates.entry(index).or_default(), candidate)?;
                    }
                }
                (_, value) => {
                    whole.insert(key, value);
                }
            }
        }
    }
    let candidates = candidates.into_values().map(Value::Object);
    whole.insert("candidates".into(), candidates.collect());
    Some(Value::Object(whole))
}

fn gemini_candidate(whole: &mut Map<String, Value>, candidate: Value) -> Option<()> {
    let Value::Object(candidate) = candidate else {
        return None;
    };
    for (key, value) in candidate {
        match (key.as_str(), value) {
            ("content", Value::Object(mut content)) => {
                let parts = content.remove("parts");
                let known = whole
                    .entry(key)
                    .or_insert_with(|| json!({"parts": []}))
                    .as_object_mut()?;
                for (key, value) in content {
                    add(known, key, value)?;
                }
                let known = known["parts"].as_array_mut()?;
                let Value::Array(parts) = parts.unwrap_or_else(|| json!([])) else {
                    return None;
                };
                for part in parts {
                    gemini_part(known, part);
                }
            }
            // It is not known whether these repeat or continue the earlier ones.
            ("citationMetadata" | "groundingMetadata", value) => add(whole, key, value)?,
            (_, value) => {
                whole.insert(key, value);
            }
        }
    }
    Some(())
}

/// Joins running text. A part with anything else, such as `thoughtSignature`, or
/// the change between thought and answer, stays a part of its own.
fn gemini_part(parts: &mut Vec<Value>, part: Value) {
    let plain = |part: &Value| {
        part["text"].is_string()
            && part
                .as_object()
                .is_some_and(|part| part.keys().all(|key| key == "text" || key == "thought"))
    };
    if let Some(last) = parts.last_mut() {
        if plain(last) && plain(&part) && last.get("thought") == part.get("thought") {
            if let (Value::String(known), Some(text)) = (&mut last["text"], part["text"].as_str()) {
                known.push_str(text);
                return;
            }
        }
    }
    parts.push(part);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(events: &[Value]) -> Vec<u8> {
        let events = events.iter().map(|event| format!("data: {event}\n\n"));
        events.collect::<String>().into_bytes()
    }

    fn merged(events: &[Value]) -> Value {
        merge(&stream(events)).unwrap().response
    }

    #[test]
    fn responses_use_the_final_event_or_its_finished_items() {
        let item = |id: &str| json!({"type":"message","id":id});
        let limits = json!({"type":"codex.rate_limits","plan_type":"pro"});
        let events = |output: Value| {
            [
                limits.clone(),
                json!({"type":"response.created","response":{"id":"r","tools":["big"]}}),
                json!({"type":"response.output_text.delta","delta":"x"}),
                json!({"type":"response.output_item.done","output_index":1,"item":item("b")}),
                json!({"type":"response.output_item.done","output_index":0,"item":item("a")}),
                json!({"type":"response.completed","response":{"id":"r","output":output,"tools":["big"],"instructions":"long","usage":{"input_tokens":3}}}),
            ]
        };
        let whole = json!({"id":"r","output":[item("a"),item("b")],"usage":{"input_tokens":3}});
        for output in [json!([]), json!([item("a"), item("b")])] {
            let merged = merge(&stream(&events(output))).unwrap();
            assert_eq!(merged.response, whole);
            assert_eq!((merged.events, &merged.others[..]), (6, &[limits.clone()][..]));
            assert_eq!(merged.echoes, ["instructions", "tools"]);
        }
        assert!(merge(&stream(&events(json!([]))[..5])).is_none(), "no final event");
        for kind in ["response.failed", "error"] {
            let mut events = events(json!([])).to_vec();
            events.push(json!({"type":kind}));
            assert!(merge(&stream(&events)).is_none());
        }
    }

    #[test]
    fn chat_joins_text_reasoning_and_interleaved_tool_calls() {
        let chunk = |delta: Value| json!({"id":"c","object":"chat.completion.chunk","created":1,"model":"m","choices":[{"index":0,"finish_reason":null,"delta":delta}]});
        let call = |index: u64, rest: Value| {
            let mut call = json!({"index":index});
            call.as_object_mut().unwrap().extend(rest.as_object().unwrap().clone());
            chunk(json!({"tool_calls":[call]}))
        };
        let events = [
            chunk(json!({"role":"assistant","content":null})),
            chunk(json!({"reasoning_content":"想"})),
            chunk(json!({"reasoning_content":"一想"})),
            chunk(json!({"content":"a"})),
            chunk(json!({"role":"assistant","content":"b"})),
            call(0, json!({"id":"t0","type":"function","function":{"name":"Read","arguments":""}})),
            call(1, json!({"id":"t1","type":"function","function":{"name":"Bash","arguments":"{\"x\""}})),
            call(0, json!({"id":"","function":{"arguments":"{}"}})),
            call(1, json!({"function":{"arguments":":1}"}})),
            json!({"id":"c","created":2,"choices":[{"index":0,"finish_reason":"tool_calls","delta":{}}]}),
            json!({"id":"c","choices":[],"usage":{"prompt_tokens":5}}),
        ];
        assert_eq!(
            merged(&events),
            json!({"id":"c","object":"chat.completion","created":1,"model":"m","usage":{"prompt_tokens":5},
                "choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":"ab","reasoning_content":"想一想","tool_calls":[
                    {"index":0,"id":"t0","type":"function","function":{"name":"Read","arguments":"{}"}},
                    {"index":1,"id":"t1","type":"function","function":{"name":"Bash","arguments":"{\"x\":1}"}}]}}]})
        );
        // A field that could be a part or a replacement keeps the stream.
        let unclear = [chunk(json!({"mystery":"a"})), chunk(json!({"mystery":"b"}))];
        assert!(merge(&stream(&unclear)).is_none());
        assert!(merge(&stream(&[chunk(json!({})), json!({"error":{"message":"x"}})])).is_none());
    }

    #[test]
    fn anthropic_rebuilds_blocks_signatures_and_tool_input() {
        let delta = |index: u64, delta: Value| json!({"type":"content_block_delta","index":index,"delta":delta});
        let start = |index: u64, block: Value| json!({"type":"content_block_start","index":index,"content_block":block});
        let events = [
            json!({"type":"message_start","message":{"id":"m","role":"assistant","content":[],"stop_reason":null,"usage":{"input_tokens":9,"output_tokens":1}}}),
            start(0, json!({"type":"thinking","thinking":"","signature":""})),
            json!({"type":"ping"}),
            delta(0, json!({"type":"thinking_delta","thinking":"hm"})),
            delta(0, json!({"type":"signature_delta","signature":"sig=="})),
            json!({"type":"content_block_stop","index":0}),
            start(1, json!({"type":"text","text":""})),
            delta(1, json!({"type":"text_delta","text":"he"})),
            delta(1, json!({"type":"text_delta","text":"y"})),
            start(2, json!({"type":"tool_use","id":"t","name":"Read","input":{}})),
            delta(2, json!({"type":"input_json_delta","partial_json":"{\"p\":"})),
            delta(2, json!({"type":"input_json_delta","partial_json":"\"a\"}"})),
            start(3, json!({"type":"tool_use","id":"u","name":"List","input":{}})),
            start(4, json!({"type":"redacted_thinking","data":"zz"})),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":7}}),
            json!({"type":"message_stop"}),
        ];
        assert_eq!(
            merged(&events),
            json!({"id":"m","role":"assistant","stop_reason":"tool_use","usage":{"input_tokens":9,"output_tokens":7},"content":[
                {"type":"thinking","thinking":"hm","signature":"sig=="},
                {"type":"text","text":"hey"},
                {"type":"tool_use","id":"t","name":"Read","input":{"p":"a"}},
                {"type":"tool_use","id":"u","name":"List","input":{}},
                {"type":"redacted_thinking","data":"zz"}]})
        );
        for extra in [
            delta(1, json!({"type":"new_delta","x":1})),
            json!({"type":"error","error":{}}),
            delta(3, json!({"type":"input_json_delta","partial_json":"{"})),
        ] {
            let mut events = events.to_vec();
            events.push(extra);
            assert!(merge(&stream(&events)).is_none());
        }
    }

    #[test]
    fn gemini_joins_text_and_keeps_signed_parts_apart() {
        let chunk = |parts: Value| json!({"candidates":[{"index":0,"content":{"role":"model","parts":parts}}],"usageMetadata":{"totalTokenCount":1}});
        let mut events = vec![
            chunk(json!([{"text":"t1","thought":true}])),
            chunk(json!([{"text":"t2","thought":true}])),
            chunk(json!([{"text":"a"}])),
            chunk(json!([{"text":"b"}])),
            chunk(json!([{"functionCall":{"name":"f","args":{}},"thoughtSignature":"s"}])),
            json!({"candidates":[{"index":0,"finishReason":"STOP"}],"usageMetadata":{"totalTokenCount":8}}),
        ];
        let whole = json!({"usageMetadata":{"totalTokenCount":8},"candidates":[{"index":0,"finishReason":"STOP","content":{"role":"model","parts":[
            {"text":"t1t2","thought":true},{"text":"ab"},{"functionCall":{"name":"f","args":{}},"thoughtSignature":"s"}]}}]});
        assert_eq!(merged(&events), whole);
        for event in &mut events {
            *event = json!({"response": event.take()});
        }
        assert_eq!(merged(&events), whole);
    }

    #[test]
    fn framing_is_read_like_a_client_does_and_anything_else_is_kept() {
        let text = ": hi\r\nevent: x\r\ndata: {\"choices\":[{\"index\":0,\r\ndata:\"delta\":{\"content\":\"a\"}}]}\r\n\r\ndata: [DONE]\r\n\r\n";
        let merged = merge(text.as_bytes()).unwrap();
        assert_eq!(merged.response["choices"][0]["message"]["content"], "a");
        assert_eq!(merged.events, 1);
        for text in [
            "",
            "data: [DONE]\n\n",
            "{\"choices\":[]}",
            "data: {\"choices\":[\n\n",
            "data: {\"type\":\"unknown\"}\n\n",
        ] {
            assert!(merge(text.as_bytes()).is_none(), "{text}");
        }
        assert!(merge(b"\x00\x00\xff").is_none());
    }
}
