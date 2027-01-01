use super::*;
use crate::native_engine::provider_runtime::messages::conversation_input;

fn screenshot(step: usize, anthropic: bool) -> Value {
    let id = format!("t{step}");
    let url = format!("shot-{step}");
    if anthropic {
        json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,
            "content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":url}}]}]})
    } else {
        json!({"role":"user","content":[
            {"type":"text","text":format!("{OPENAI_TOOL_IMAGES}{id}:")},
            {"type":"image_url","image_url":{"url":url}}
        ]})
    }
}

fn request(api: &str, rows: &[Value], expected: usize) -> Vec<Value> {
    let history = Value::Array(rows.to_vec());
    if api == "anthropic" {
        let mut messages: Vec<AnthropicMessage> = serde_json::from_value(history).unwrap();
        assert_eq!(trim_anthropic_tool_images(&mut messages), expected);
        return messages.into_iter().map(|m| json!(m)).collect();
    }
    let mut messages: Vec<OpenAIMessage> = serde_json::from_value(history).unwrap();
    assert_eq!(trim_openai_tool_images(&mut messages), expected);
    conversation_input(api, messages, "fixture", "fixture", Default::default()).unwrap()
}

#[test]
fn sparse_screenshots_expire_only_during_compaction() {
    let shots = [1];
    for api in ["openai-responses", "openai-completions", "anthropic"] {
        let mut history = Vec::new();
        let mut previous = Vec::new();
        let mut changes = Vec::new();
        for step in 1..=49 {
            history.push(json!({"role":"assistant","content":format!("step {step}")}));
            if shots.contains(&step) {
                history.push(screenshot(step, api == "anthropic"));
            }
            let expired = 0;
            let input = request(api, &history, expired);
            if !serde_json::to_vec(&input[..previous.len()])
                .unwrap()
                .eq(&serde_json::to_vec(&previous).unwrap())
            {
                changes.push(step);
            }
            let payload = serde_json::to_string(&input).unwrap();
            for (index, shot) in shots.iter().enumerate() {
                assert_eq!(
                    payload.contains(&format!("\"shot-{shot}\"")),
                    *shot <= step && index >= expired,
                    "{api} step {step}, shot {shot}"
                );
            }
            previous = input;
        }
        assert!(changes.is_empty(), "{api}");
        let model = serde_json::from_value(
            json!({"id":"fixture","name":"fixture","enabled":true,"supports_web_search":false}),
        )
        .unwrap();
        prepare_compaction(&mut history, &model);
        assert!(!json!(history).to_string().contains("shot-1"));
    }
}

#[test]
fn crossing_the_count_limit_rewrites_each_protocol_prefix_once() {
    for api in ["openai-responses", "openai-completions", "anthropic"] {
        let mut rows = Vec::new();
        let mut previous = Vec::new();
        let mut changes = Vec::new();
        for step in 1..=30 {
            rows.push(json!({"role":"assistant","content":"step"}));
            rows.push(screenshot(step, api == "anthropic"));
            let input = request(api, &rows, if step > MAX_TOOL_IMAGES { 11 } else { 0 });
            if !input.starts_with(&previous) {
                changes.push(step);
            }
            previous = input;
        }
        assert_eq!(changes, [21], "{api}");
    }
}

#[test]
fn aging_out_one_image_does_not_undo_a_larger_budget_eviction() {
    let model = serde_json::from_value(
        json!({"id":"fixture","name":"fixture","enabled":true,"supports_web_search":false}),
    )
    .unwrap();
    let mut history = vec![json!({"role":"user","origin":"typed","content":[
        {"type":"image_url","image_url":{"url":"pasted"}}
    ]})];
    for step in 1..=33 {
        history.push(json!({"role":"assistant","content":"step"}));
        if step == 1 {
            history.push(screenshot(1, false));
        } else if step == 17 {
            history.extend((2..=11).map(|n| screenshot(n, false)));
        } else if step == 18 {
            history.extend((12..=21).map(|n| screenshot(n, false)));
        }
        if step >= 31 {
            let live = request("openai-responses", &history, 11);
            let mut compact = history.clone();
            prepare_compaction(&mut compact, &model);
            for rows in [live, compact] {
                let payload = serde_json::to_string(&rows).unwrap();
                assert!(payload.contains("pasted"));
                for n in 1..=21 {
                    assert_eq!(payload.contains(&format!("\"shot-{n}\"")), n >= 12);
                }
            }
        }
    }
}
