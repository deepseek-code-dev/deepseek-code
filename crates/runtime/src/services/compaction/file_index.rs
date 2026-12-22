//! A bounded navigation aid, never a cache of file contents or proof of freshness.
use super::{credentials, GeneratedSummary};
use crate::db::{model_results::result_occurrence, session_store::SessionRead};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_BYTES: usize = 2048;
const MAX_PATHS: usize = 20;
const HEADER: &str = "File investigation (requested ranges, not current contents). Recover earlier conclusions with ContextSearch (range \"before\", query by path); Read again for current code and before editing.\n";

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Index(Vec<Entry>);

#[derive(Serialize, Deserialize)]
struct Entry {
    path: String,
    ranges: Vec<String>,
    modified: bool,
}

impl Index {
    fn read(&mut self, args: &Value) {
        let Some(path) = args["file_path"].as_str() else {
            return;
        };
        let path = path.strip_prefix("./").unwrap_or(path);
        if path.is_empty() || path.len() > 512 || path.contains(char::is_control) {
            return;
        }
        let mut entry = match self.0.iter().position(|e| e.path == path) {
            Some(i) => self.0.remove(i),
            None => Entry {
                path: path.to_owned(),
                ranges: Vec::new(),
                modified: false,
            },
        };
        if args["offset"].is_u64() || args["limit"].is_u64() {
            let start = args["offset"].as_u64().unwrap_or(1).max(1);
            let limit = args["limit"].as_u64().unwrap_or(2000).max(1);
            let range = format!("L{start}-{}", start.saturating_add(limit - 1));
            entry.ranges.retain(|r| r != &range);
            entry.ranges.insert(0, range);
            entry.ranges.truncate(3);
        }
        self.0.insert(0, entry);
        self.0.truncate(MAX_PATHS);
    }

    fn modified(&mut self, path: &str) {
        let path = path.strip_prefix("./").unwrap_or(path);
        if let Some(i) = self.0.iter().position(|e| e.path == path) {
            let mut entry = self.0.remove(i);
            entry.modified = true;
            self.0.insert(0, entry);
        }
    }

    pub(super) fn record(&mut self, name: &str, args: &Value, output: &str) {
        match name {
            "Read" => {
                if let Some(files) = args["files"].as_array() {
                    // Partial successes retain per-input status in order. Never
                    // take a path or a textual excerpt from a Read result.
                    let metadata = serde_json::from_str::<Value>(output).unwrap_or_default();
                    for (i, file) in files.iter().enumerate() {
                        if metadata["files"][i]["ok"] != false {
                            self.read(file);
                        }
                    }
                } else {
                    self.read(args);
                }
            }
            "ApplyPatch" => {
                let metadata = serde_json::from_str::<Value>(output).unwrap_or_default();
                if let Some(applied) = metadata["applied"].as_array() {
                    for change in applied {
                        for key in ["raw_path", "path", "destination", "destination_raw"] {
                            if let Some(path) = change[key].as_str() {
                                self.modified(path);
                            }
                        }
                    }
                } else if let Some(patch) = args["patch"].as_str() {
                    if let Ok(parsed) = crate::tools::apply_patch::parse_patch(patch) {
                        for path in parsed.checkpoint_paths() {
                            self.modified(&path);
                        }
                    }
                }
            }
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
                if let Some(path) = args["file_path"]
                    .as_str()
                    .or(args["notebook_path"].as_str())
                {
                    self.modified(path);
                }
            }
            _ => {}
        }
    }

    pub(super) fn sanitize(&mut self, secrets: &[String]) {
        self.0
            .retain(|e| credentials::masked(&e.path, secrets) == e.path);
    }

    pub(super) fn render(&self, budget: usize) -> String {
        let mut text = String::new();
        for entry in &self.0 {
            let mut line = format!("- Read {}", entry.path);
            if !entry.ranges.is_empty() {
                line.push_str(&format!(" ({})", entry.ranges.join(", ")));
            }
            if entry.modified {
                line.push_str(" [modified]");
            }
            if HEADER.len() + text.len() + line.len() + 1 <= budget.min(MAX_BYTES) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        if !text.is_empty() {
            text.insert_str(0, HEADER);
        }
        text
    }

    pub(crate) fn append_to(&self, summary: &mut GeneratedSummary) {
        if summary.native.is_some() || summary.text.trim().is_empty() {
            return;
        }
        // Respect generation's 32,000-character limit without clipping its text.
        let room = 32_000usize.saturating_sub(summary.text.chars().count());
        let index = self.render(room.min(MAX_BYTES).saturating_sub(2));
        if !index.is_empty() && !summary.text.trim_end().ends_with(index.trim_end()) {
            summary.text.push_str("\n\n");
            summary.text.push_str(index.trim_end());
        }
    }
}

// Use only durable tool occurrences inside the selected cut. Host-provided
// history can lack a matching result; missing evidence must not block a cut.
pub(crate) fn collect(rows: &[Value], session: &SessionRead<'_>) -> Index {
    let mut index = Index::default();
    for row in rows {
        if row["origin"] == "compaction" {
            if let Some(id) = row["id"].as_str() {
                if let Ok(Some(previous)) = session.local_summary_state(id) {
                    index = previous.files;
                }
            }
        }
        let mut visit = |id: &str| {
            let Ok(tool) = session.compaction_result(id) else {
                return;
            };
            if tool.is_error
                || !matches!(
                    tool.name.as_str(),
                    "Read" | "ApplyPatch" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit"
                )
            {
                return;
            }
            if let (Some(input), Some(output)) = (tool.input, tool.model_text) {
                if let Ok(args) = serde_json::from_str(&input) {
                    index.record(&tool.name, &args, &output);
                }
            }
        };
        if row["role"] == "tool" {
            if let Some(id) = result_occurrence(row, "tool_call_id") {
                visit(id);
            }
        } else if row["origin"] == "tool_result" {
            for part in row["content"].as_array().into_iter().flatten() {
                if part["type"] == "tool_result" {
                    if let Some(id) = result_occurrence(part, "tool_use_id") {
                        visit(id);
                    }
                }
            }
        }
    }
    index.sanitize(&credentials::user_secrets(rows));
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_summary_indexes_ranges_not_bodies_and_ignores_unchanged_paths() {
        let mut index = Index::default();
        index.record(
            "Read",
            &json!({"files":[{"file_path":"./a.rs","offset":10,"limit":3},
                {"file_path":"missing"},{"file_path":"b.rs"}]}),
            r#"{"files":[{"ok":true},{"ok":false},{"ok":true}],"content":"PRIVATE"}"#,
        );
        for _ in 0..2 {
            index.record(
                "Read",
                &json!({"file_path":"a.rs","limit":5}),
                "PRIVATE FILE",
            );
        }
        index.record(
            "ApplyPatch",
            &json!({"patch":"PRIVATE PATCH"}),
            r#"{"applied":[{"raw_path":"a.rs"}],"unchanged":["b.rs"]}"#,
        );
        let mut summary = GeneratedSummary::from("Decision");
        index.append_to(&mut summary);
        index.append_to(&mut summary);
        assert_eq!(summary.text.matches(HEADER).count(), 1);
        assert!(summary.text.contains("Read a.rs (L1-5, L10-12) [modified]"));
        assert!(summary.text.contains("Read b.rs"));
        assert_eq!(summary.text.matches("[modified]").count(), 1);
        assert!(!summary.text.contains("PRIVATE") && !summary.text.contains("missing"));
        assert!(summary.text.contains("ContextSearch") && summary.text.contains("Read again"));
    }

    #[test]
    fn bounded_index_omits_secrets_and_never_changes_native_or_full_summaries() {
        let mut index = Index::default();
        for i in 0..50 {
            index.read(&json!({"file_path":format!("{i}/{}", "源".repeat(100))}));
        }
        index.read(&json!({"file_path":"private-value/src.rs"}));
        index.read(&json!({"file_path":"file\nspoofed"}));
        index.sanitize(&["private-value".into()]);
        assert!(index.0.len() <= MAX_PATHS);
        let text = index.render(usize::MAX);
        assert!(text.len() <= MAX_BYTES && text.contains("Read 49/"));
        assert!(!text.contains("private-value") && !text.contains("spoofed"));
        assert!(index.render(20).is_empty());
        let mut summary = GeneratedSummary::from("源".repeat(32_000));
        index.append_to(&mut summary);
        assert_eq!(summary.text.chars().count(), 32_000);
        summary.text = "sealed".into();
        summary.native = Some(json!({"compaction":true}));
        index.append_to(&mut summary);
        assert_eq!(summary.text, "sealed");
    }
}
