//! The compact window is a prefix, before any regular tool exchanges. Only
//! visit plaintext tool-image groups, not arbitrary user or encrypted items.
use super::{omitted_count, parse_tool_image_header, OMITTED_TOOL_IMAGE, SEEN};
use serde_json::{json, Value};

fn visit(window: &mut Value, mut f: impl FnMut(&mut Value)) {
    if window["compaction"] != true || window["api"] != "openai-responses" {
        return;
    }
    let Some(items) = window.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    for item in items {
        if item["role"] != "user"
            || !matches!(item["type"].as_str(), None | Some("message"))
            || item.get("encrypted_content").is_some()
        {
            continue;
        }
        let Some(parts) = item.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        let mut tool = false;
        for part in parts {
            match part["type"].as_str() {
                Some("input_text") => {
                    let text = part["text"].as_str().unwrap_or_default();
                    tool = parse_tool_image_header(text).is_some()
                        || (tool && text == OMITTED_TOOL_IMAGE);
                }
                Some("input_image") if tool && part["image_url"].is_string() => f(part),
                _ => tool = false,
            }
        }
    }
}

pub(super) fn collect(window: &mut Value, sizes: &mut Vec<(usize, usize)>) {
    visit(window, |part| {
        sizes.push((part["image_url"].as_str().map_or(0, str::len), SEEN))
    });
}

pub(super) fn omit(window: &mut Value, remaining: &mut usize) {
    if *remaining == 0 {
        return;
    }
    visit(window, |part| {
        if *remaining > 0 {
            *part = json!({"type":"input_text","text":OMITTED_TOOL_IMAGE});
            *remaining -= 1;
        }
    });
}

pub(crate) fn trim_window(window: &mut Value) {
    let mut sizes = Vec::new();
    collect(window, &mut sizes);
    omit(window, &mut omitted_count(sizes));
}

#[cfg(test)]
mod tests;
