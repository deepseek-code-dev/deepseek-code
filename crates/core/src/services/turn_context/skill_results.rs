use super::{InvokedSkill, Value};

// Match complete structured results, never a quoted skill in a notification,
// a summary, a compacted placeholder or an opaque reasoning item.
pub(super) fn visible(messages: &[Value]) -> Vec<InvokedSkill> {
    let mut results = Vec::new();
    let mut read = |content: &Value| {
        let Some(text) = content.as_str().filter(|t| t.contains("\"instructions\"")) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let items = if value["execution"] == "batch" {
            value["results"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
        } else {
            std::slice::from_ref(&value)
        };
        for item in items {
            if !matches!(item["execution"].as_str(), Some("inline" | "recall")) {
                continue;
            }
            if let (Some(name), Some(path), Some(content)) = (
                item["skill"].as_str(),
                item["path"].as_str(),
                item["instructions"].as_str(),
            ) {
                results.push(InvokedSkill {
                    name: name.into(),
                    path: path.into(),
                    content: content.into(),
                });
            }
        }
    };
    for row in messages {
        if row["role"] == "tool" {
            read(&row["content"]);
        } else if row["role"] == "user" {
            for block in row["content"].as_array().into_iter().flatten() {
                if block["type"] == "tool_result" {
                    read(&block["content"]);
                    for part in block["content"].as_array().into_iter().flatten() {
                        read(&part["text"]);
                    }
                }
            }
        }
        let window = &row["provider_content"];
        if window["compaction"] == true {
            for item in window
                .get("model_items")
                .unwrap_or(&window["items"])
                .as_array()
                .into_iter()
                .flatten()
            {
                if item["type"] == "function_call_output" {
                    read(&item["output"]);
                }
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::super::{compacted_skills, invoked_skills_reminder, Entry, InvokedSkill};
    use serde_json::json;

    #[test]
    fn only_the_exact_visible_skill_body_blocks_recall() {
        let entry = Entry {
            key: "message:notice".into(),
            occurrence: 0,
            blocks: vec![],
            skill: Some(InvokedSkill {
                name: "a".into(),
                path: "a.md".into(),
                content: "saved".into(),
            }),
        };
        let entries = [entry.clone(), entry];
        let batch = json!({"execution":"batch","results":[{"execution":"inline","skill":"a","path":"a.md","instructions":"saved"}]}).to_string();
        let notice = json!({"role":"user","_delivery_id":"notice","content":batch});
        let reminder = invoked_skills_reminder(&entries, std::slice::from_ref(&notice)).unwrap();
        let mut rows = vec![
            notice,
            json!({"role":"user","content":[{"type":"tool_result","content":[{"type":"text","text":batch}]}]}),
        ];
        assert!(compacted_skills(&entries, &rows).is_empty());
        assert_eq!(invoked_skills_reminder(&entries, &rows).unwrap(), reminder);
        rows[1] = json!({"role":"user","provider_content":{"compaction":true,"items":[{"type":"function_call_output","output":batch}]}});
        assert!(compacted_skills(&entries, &rows).is_empty());
        rows[1]["provider_content"]["model_items"] =
            json!([{"type":"function_call_output","output":batch.replace("saved", "other")}]);
        assert_eq!(compacted_skills(&entries, &rows).len(), 1);
    }
}
