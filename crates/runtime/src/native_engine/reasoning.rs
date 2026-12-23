//! Replay rules shared by the Responses persistence and request paths.

use serde_json::Value;

/// A reasoning item is replayable when it carries opaque provider state or a
/// non-empty plaintext summary/content part.
pub(crate) fn replayable(item: &Value) -> bool {
    item["type"] == "reasoning" && (has_encrypted(item) || has_plaintext(item))
}

fn has_encrypted(item: &Value) -> bool {
    item["encrypted_content"]
        .as_str()
        .is_some_and(|text| !text.trim().is_empty())
}

fn has_plaintext(item: &Value) -> bool {
    ["summary", "content"].into_iter().any(|field| {
        item[field].as_array().is_some_and(|parts| {
            parts
                .iter()
                .any(|part| part["text"].as_str().is_some_and(|text| !text.trim().is_empty()))
        })
    })
}

/// For display only. Compare a single item's complete fields before trimming or
/// adding separators: providers can split identical text at different offsets.
pub(crate) fn display_parts<'a>(
    summary: impl Iterator<Item = &'a str> + Clone,
    content: impl Iterator<Item = &'a str> + Clone,
) -> impl Iterator<Item = &'a str> {
    let duplicate = summary
        .clone()
        .flat_map(str::bytes)
        .eq(content.clone().flat_map(str::bytes));
    summary
        .chain((!duplicate).then_some(content).into_iter().flatten())
        .filter(|text| !text.trim().is_empty())
}

/// Only the normalized text of a reasoning block is portable across issuers.
fn text_parts<'a>(item: &'a Value, field: &'static str) -> impl Iterator<Item = &'a str> + Clone {
    item[field]
        .as_array()
        .filter(|_| item["type"] == "reasoning")
        .into_iter()
        .flatten()
        .filter(move |part| {
            matches!(
                (field, part["type"].as_str()),
                ("summary", Some("summary_text") | None)
                    | ("content", Some("reasoning_text") | None)
            )
        })
        .filter_map(|part| part["text"].as_str())
}

pub(crate) fn fragment_parts(item: &Value) -> impl Iterator<Item = &str> {
    display_parts(text_parts(item, "summary"), text_parts(item, "content"))
}

pub(crate) fn plaintext_only(item: &Value, summary_only: bool) -> Option<Value> {
    let mut portable = serde_json::json!({"type":"reasoning"});
    for (field, kind) in [("summary", "summary_text"), ("content", "reasoning_text")] {
        // Codex rejects nonempty reasoning.content. Never relabel raw text as a summary.
        if (summary_only && field == "content") || !item[field].is_array() {
            continue;
        }
        let parts: Vec<_> = text_parts(item, field)
            .filter(|text| !text.trim().is_empty())
            .map(|text| serde_json::json!({"type":kind,"text":text}))
            .collect();
        portable[field] = Value::Array(parts);
    }
    has_plaintext(&portable).then_some(portable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encrypted_and_plaintext_items_are_replayable() {
        assert!(replayable(&json!({
            "type": "reasoning",
            "encrypted_content": "opaque"
        })));
        assert!(replayable(&json!({
            "type": "reasoning",
            "summary": [{"type": "summary_text", "text": "plan"}]
        })));
        assert!(replayable(&json!({
            "type": "reasoning",
            "content": [{"type": "reasoning_text", "text": "plan"}]
        })));
    }

    #[test]
    fn empty_shells_and_other_items_are_not_replayable() {
        assert!(!replayable(&json!({
            "type": "reasoning",
            "summary": [],
            "encrypted_content": "   "
        })));
        assert!(!replayable(&json!({
            "type": "reasoning",
            "summary": [{"type": "summary_text", "text": " "}]
        })));
        assert!(!replayable(&json!({
            "type": "message",
            "summary": [{"type": "summary_text", "text": "not reasoning"}]
        })));
    }

    #[test]
    fn plaintext_only_strips_the_issuer_bound_blob_and_id() {
        let item = json!({
            "type": "reasoning",
            "id": "rs_1",
            "metadata": {"trace":"issuer only"},
            "summary": [{"type": "summary_text", "text": "plan", "annotations":[{"url":"private"}]}],
            "encrypted_content": "opaque"
        });
        let portable = plaintext_only(&item, false).unwrap();
        assert_eq!(
            portable,
            json!({"type":"reasoning","summary":[{"type":"summary_text","text":"plan"}]})
        );
        assert!(portable.get("encrypted_content").is_none());
        // An ID the target never issued makes Codex-style upstreams reject the
        // whole request with `Item with id ... not found`.
        assert!(portable.get("id").is_none());
    }

    #[test]
    fn encrypted_only_reasoning_has_no_portable_form() {
        let item = json!({"type":"reasoning", "encrypted_content":"opaque"});
        assert!(plaintext_only(&item, false).is_none());
        assert!(plaintext_only(&item, true).is_none());
    }
}
