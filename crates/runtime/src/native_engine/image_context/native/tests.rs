use super::*;
use crate::native_engine::{
    image_context::{prepare_compaction, trim_openai_tool_images, IMAGE_BATCH_STEPS},
    openai_client::OpenAIMessage,
    provider_runtime::messages::conversation_input,
    tool_loop::{prepare_native_window, seal_native_window},
};

fn window(count: usize) -> Value {
    let mut parts =
        vec![json!({"type":"input_text","text":"Image content from tool result t (/old.png):"})];
    parts.extend((0..count).map(|n| json!({"type":"input_image","image_url":format!("old-{n}")})));
    parts.extend([
        json!({"type":"input_text","text":"Image content from tool result is quoted here:"}),
        json!({"type":"input_image","image_url":"user-photo"}),
    ]);
    json!({"api":"openai-responses","compaction":true,"items":[
        {"role":"user","type":"message","content":parts},
        {"type":"compaction","encrypted_content":"opaque"}
    ]})
}

fn rows(window: Value) -> Vec<Value> {
    vec![
        json!({"role":"user","content":"cut","provider_content":window}),
        json!({"role":"user","content":[
            {"type":"text","text":"Image content from tool result latest:"},
            {"type":"image_url","image_url":{"url":"fresh"}}
        ]}),
    ]
}

fn input(rows: Vec<Value>, expected: usize) -> Vec<Value> {
    let mut messages: Vec<OpenAIMessage> = serde_json::from_value(Value::Array(rows)).unwrap();
    assert_eq!(trim_openai_tool_images(&mut messages), expected);
    assert_eq!(trim_openai_tool_images(&mut messages), 0);
    conversation_input(
        "openai-responses",
        messages,
        "fixture",
        "fixture",
        Default::default(),
    )
    .unwrap()
}

#[test]
fn mixed_budget_survives_two_cuts_and_restart_without_touching_gateway_items() {
    let mut saved = window(31);
    let original = saved["items"].clone();
    seal_native_window(&mut saved, None, "s");
    assert_eq!(saved["items"], original);
    let mut restored: Value = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
    prepare_native_window(&mut restored, None, "s");
    let mut history = rows(restored);
    // 31 -> 20 in the sealed model copy; the fresh image triggers 20+1 -> 10.
    let request = input(history.clone(), 11);
    let content = &request[0]["content"];
    assert_eq!(content[22]["text"], OMITTED_TOOL_IMAGE);
    assert_eq!(content[23]["image_url"], "old-22");
    assert_eq!(content[33]["image_url"], "user-photo");
    assert_eq!(request[1], original[1]);
    assert_eq!(request[2]["content"][1]["image_url"], "fresh");

    let model = serde_json::from_value(
        json!({"id":"fixture","name":"fixture","enabled":true,"supports_web_search":false}),
    )
    .unwrap();
    prepare_compaction(&mut history, &model);
    let next = input(history, 0);
    let mut second = json!({"api":"openai-responses","compaction":true,"items":next});
    seal_native_window(&mut second, None, "s");
    prepare_native_window(&mut second, None, "s");
    let replay = input(
        vec![json!({"role":"user","content":"cut2","provider_content":second})],
        0,
    );
    assert_eq!(replay, next);
    assert_eq!(replay[0]["content"][31]["text"], OMITTED_TOOL_IMAGE);
    assert!(replay[0]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("/old.png"));
    assert_eq!(replay[0]["content"][33]["image_url"], "user-photo");
    assert_eq!(saved["items"], original);
}

#[test]
fn only_byte_budget_applies_below_the_count_limit() {
    let mut large = window(2);
    // Together over the limit; the newer one alone fits after the cleanup.
    for (n, size) in [(1, 3_100_000), (2, 2_900_000)] {
        large["items"][0]["content"][n]["image_url"] = json!("x".repeat(size));
    }
    assert_eq!(
        input(rows(large), 1)[0]["content"][1]["text"],
        OMITTED_TOOL_IMAGE
    );
    let mut history = rows(window(1));
    let fresh = history.pop().unwrap();
    history.extend((0..IMAGE_BATCH_STEPS).map(|_| json!({"role":"assistant","content":"step"})));
    history.push(fresh);
    let request = input(history, 0);
    assert_eq!(request[0]["content"][1]["image_url"], "old-0");
    assert_eq!(request.last().unwrap()["content"][1]["image_url"], "fresh");
}
