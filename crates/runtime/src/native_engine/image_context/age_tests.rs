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
fn sparse_screenshots_change_the_request_prefix_only_at_batch_boundaries() {
    // A sliding 16-step cutoff would rewrite six different prefixes by step 31.
    let shots = [1, 3, 6, 8, 11, 14, 18, 23];
    for api in ["openai-responses", "openai-completions", "anthropic"] {
        let mut history = Vec::new();
        let mut previous = Vec::new();
        let mut changes = Vec::new();
        for step in 1..=49 {
            history.push(json!({"role":"assistant","content":format!("step {step}")}));
            if shots.contains(&step) {
                history.push(screenshot(step, api == "anthropic"));
            }
            let expired = match step {
                1..=31 => 0,
                32..=47 => 6,
                _ => 8,
            };
            let input = request(api, &history, expired);
            if !input.starts_with(&previous) {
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
        assert_eq!(changes, [32, 48], "{api}");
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
            history.extend((2..=13).map(|n| screenshot(n, false)));
        }
        if step >= 31 {
            let live = request("openai-responses", &history, 9);
            let mut compact = history.clone();
            prepare_compaction(&mut compact, &model);
            for rows in [live, compact] {
                let payload = serde_json::to_string(&rows).unwrap();
                assert!(payload.contains("pasted"));
                for n in 1..=13 {
                    assert_eq!(payload.contains(&format!("\"shot-{n}\"")), n >= 10);
                }
            }
        }
    }
}
