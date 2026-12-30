use super::{
    bash_compact, diff_compact, model_output, read_compact, PendingToolCall, ToolLoopExecutor,
};
use serde_json::Value;
use std::path::Path;

#[derive(Clone)]
struct Entry {
    id: String,
    input: Value,
    version: Vec<u8>,
    shown: String,
    diff: Option<String>,
    visible: bool,
}

#[derive(Clone, Default)]
pub(super) struct Coverage(Vec<Entry>);

impl Coverage {
    // Completion alone isn't visibility: parallel calls share a request, and
    // projection or compaction can replace a result before the next request.
    pub(super) fn observe(&mut self, history: &[Value]) {
        if self.0.is_empty() {
            return;
        }
        let mut sent = std::collections::HashSet::new();
        for row in history {
            if row["role"] == "tool" {
                sent.insert((row["tool_call_id"].as_str(), row["content"].as_str()));
            } else if row["role"] == "user" {
                for block in row["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_result" {
                        sent.insert((block["tool_use_id"].as_str(), block["content"].as_str()));
                    }
                }
            }
        }
        self.0.retain_mut(|e| {
            e.visible = sent.contains(&(Some(e.id.as_str()), Some(e.shown.as_str())));
            e.visible
        });
    }

    fn track(
        &mut self,
        call: &PendingToolCall,
        input: &Value,
        version: Vec<u8>,
        shown: &str,
        diff: Option<String>,
    ) {
        self.0.push(Entry {
            id: call.provider_id.clone(),
            input: input.clone(),
            version,
            shown: shown.into(),
            diff,
            visible: false,
        });
        let mut bytes = 0;
        let keep = self
            .0
            .iter()
            .rev()
            .take(128)
            .take_while(|e| {
                bytes += e.shown.len() + e.diff.as_ref().map_or(0, String::len);
                bytes <= 2 * 1024 * 1024
            })
            .count();
        self.0.drain(..self.0.len() - keep);
    }
}

fn git_version(cwd: &Path) -> Option<Vec<u8>> {
    let git = cwd
        .ancestors()
        .map(|p| p.join(".git"))
        .find(|p| p.exists())?;
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let reference = if let Some(name) = head.trim().strip_prefix("ref: refs/") {
        if name.contains("..") || name.contains('\\') || name.starts_with('/') {
            return None;
        }
        std::fs::read_to_string(git.join("refs").join(name)).ok()?
    } else {
        String::new()
    };
    let index = std::fs::metadata(git.join("index")).ok()?;
    Some(
        format!(
            "{cwd:?}:{head}:{reference}:{}:{:?}",
            index.len(),
            index.modified().ok()?
        )
        .into_bytes(),
    )
}

// Keep the full result for ToolScript and the transcript. Only the model sees
// this view, pinned like compact Reads so replay uses the same filters.
fn compact_context_search(input: &Value, output: &str) -> Option<String> {
    let mut stream = serde_json::Deserializer::from_str(output).into_iter::<Value>();
    let mut result = stream.next()?.ok()?;
    let page = result.as_object_mut()?;
    if !input["boundary_id"].is_string() {
        page.remove("boundary_id");
    }
    if page.get("has_more") == Some(&Value::Bool(false)) || page.contains_key("next_cursor") {
        page.remove("has_more");
    }
    if page.get("scan_truncated") == Some(&Value::Bool(false)) {
        page.remove("scan_truncated");
    }
    if page.get("skipped_structured_sources")?.as_u64()? == 0 {
        page.remove("skipped_structured_sources");
    }
    for hit in page.get_mut("matches")?.as_array_mut()? {
        let hit = hit.as_object_mut()?;
        hit.remove("turn_id");
        hit.remove("timestamp");
        hit.remove("excerpt_truncated"); // The excerpt already marks clipped edges with …
        if hit.get("role") == input.get("role") {
            hit.remove("role");
        }
    }
    Some(format!("{result}{}", &output[stream.byte_offset()..]))
}

impl ToolLoopExecutor {
    fn read_version(&self, input: &Value) -> Option<Vec<u8>> {
        let files = input["files"]
            .as_array()
            .map_or(std::slice::from_ref(input), Vec::as_slice);
        let cwd = Path::new(self.get_workspace_cwd());
        let paths = files
            .iter()
            .map(|f| cwd.join(f["file_path"].as_str()?).canonicalize().ok())
            .collect::<Option<Vec<_>>>()?;
        self.session_search_storage()?
            .read(|conn, _| {
                let mut stmt = conn.prepare_cached(
                    "SELECT digest FROM deepseek_code_file_read_stamps WHERE path=?",
                )?;
                let mut key = Vec::new();
                for path in paths {
                    let bytes = path.as_os_str().as_encoded_bytes();
                    let digest: Vec<u8> = stmt.query_row([bytes], |r| r.get(0))?;
                    key.extend_from_slice(&bytes.len().to_le_bytes());
                    key.extend_from_slice(bytes);
                    key.extend(digest);
                }
                Ok(key)
            })
            .ok()
    }

    pub(super) fn compact_result(
        &mut self,
        call: &PendingToolCall,
        input: &Value,
        output: &str,
        failed: bool,
    ) -> Option<String> {
        if call.name == crate::tools::context_search::NAME && !failed {
            return compact_context_search(input, output);
        }
        if !matches!(call.name.as_str(), "Read" | "Bash") {
            return None;
        }
        let root = self
            .search_config_path
            .as_deref()
            .and_then(crate::data_layout::data_root_of);
        let config: Value = root
            .and_then(|r| std::fs::read(r.join("config/settings.json")).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let tools = &config["tools"];
        if call.name == "Read" {
            if failed {
                return None;
            }
            // Versions are known for the files of this computer only.
            let version = (tools["deduplicate_read_output"] != false
                && self.remote_for("Read", input).is_none())
                .then(|| self.read_version(input))
                .flatten();
            let previous = self
                .coverage
                .0
                .iter()
                .filter(|e| e.visible && e.diff.is_none() && Some(&e.version) == version.as_ref())
                .map(|e| (&e.input, e.shown.as_str()))
                .collect::<Vec<_>>();
            let shown = read_compact::compact(
                input,
                output,
                &previous,
                tools["compact_read_output"] != false,
                version.is_some(),
            );
            if let (Some(key), Some(text)) = (version, shown.as_deref()) {
                self.coverage.track(call, input, key, text, None);
            }
            return shown;
        }
        let root = root?;
        let command = input["command"].as_str()?;
        let cwd = self.recovery_cwd("Bash", input);
        if !crate::config::command_output::enabled(Some(root), Path::new(&cwd)) {
            return None;
        }
        let raw = output.strip_prefix("Error: ").unwrap_or(output);
        let mut result: Value = serde_json::from_str(raw).ok()?;
        let diff =
            tools["deduplicate_git_diff"] == true && command.trim_start().starts_with("git diff");
        let mut prior = None;
        if diff {
            // Invalidate even on failure or a delta: never compare a later
            // snapshot against an older full result across an intervening one.
            if let Some(i) = self
                .coverage
                .0
                .iter()
                .position(|e| e.diff.is_some() && e.input["command"] == command)
            {
                prior = Some(self.coverage.0.remove(i));
            }
        }
        if ["backgrounded", "stdout_truncated", "stderr_truncated"]
            .iter()
            .any(|k| result[*k] == true)
        {
            return None;
        }
        let mut changed = false;
        if diff && !failed {
            let key = git_version(Path::new(&cwd))?;
            let stdout = result["stdout"].as_str()?;
            let before = prior
                .filter(|e| e.visible && e.version == key && input["force"] != true)
                .and_then(|e| e.diff);
            if let Some(delta) = before.and_then(|s| diff_compact::compact(command, stdout, &[&s]))
            {
                result["stdout"] = delta.into();
                changed = true;
            } else if !stdout.is_empty()
                && stdout.len() < crate::performance::MODEL_TOOL_OUTPUT_BYTES
            {
                let shown = self.ordinary_preview("Bash", output, Some(&call.id));
                if shown.contains(stdout) {
                    self.coverage
                        .track(call, input, key, &shown, Some(stdout.into()));
                }
                return Some(shown);
            }
        } else if input["force"] != true {
            for stream in ["stdout", "stderr"] {
                if let Some(text) = result[stream].as_str().and_then(|s| {
                    bash_compact::compact(
                        command,
                        s,
                        tools["compact_search_output"] != false,
                        tools["summarize_test_output"] != false,
                    )
                }) {
                    result[stream] = text.into();
                    changed = true;
                }
            }
        }
        if !changed {
            return None;
        }
        let mut text = model_output::render(
            "Bash",
            &format!("{}{}", &output[..output.len() - raw.len()], result),
            None,
        );
        if text.len() > crate::performance::MODEL_TOOL_OUTPUT_BYTES {
            return None;
        }
        let original = model_output::render("Bash", output, None);
        if !text.contains("[warning: 0 tests ran]")
            && original.len() <= text.len() + root.as_os_str().len() + 110
        {
            return None;
        }
        text.push_str(&crate::performance::save_tool_output_note(root, &original).ok()?);
        (text.len() <= crate::performance::MODEL_TOOL_OUTPUT_BYTES).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn context_search_model_view_preserves_pagination_warnings_and_hooks() {
        let mut page = json!({"boundary_id":"b","matches":[],"has_more":false,
            "scan_truncated":false,"skipped_structured_sources":0});
        assert_eq!(
            compact_context_search(&json!({}), &page.to_string()).unwrap(),
            r#"{"matches":[]}"#
        );
        page["scan_truncated"] = json!(true);
        page["skipped_structured_sources"] = json!(2);
        page["next_cursor"] = json!("next");
        page["matches"] = json!([{"session_id":"s","message_id":"m","role":"user",
            "excerpt":"…needle","excerpt_truncated":true,"match_truncated":true,
            "recovery_path":"saved","invalid_utf8":true}]);
        let text = compact_context_search(&json!({}), &format!("{page}\nhook")).unwrap();
        let shown: Value = serde_json::from_str(text.strip_suffix("\nhook").unwrap()).unwrap();
        assert_eq!(
            shown,
            json!({"matches":[{"session_id":"s","message_id":"m","role":"user",
            "excerpt":"…needle","match_truncated":true,"recovery_path":"saved","invalid_utf8":true}],
            "scan_truncated":true,"skipped_structured_sources":2,"next_cursor":"next"})
        );
        assert!(compact_context_search(&json!({}), "not a page").is_none());
    }

    #[test]
    fn only_exact_visible_occurrences_cover_lines() {
        for row in [
            json!({"role":"tool","tool_call_id":"a","content":"shown"}),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":"shown"}]}),
        ] {
            let mut seen = Coverage::default();
            for (id, text) in [("a", "shown"), ("a", "replaced"), ("b", "shown")] {
                let call = PendingToolCall {
                    provider_id: id.into(),
                    id: id.into(),
                    name: "Read".into(),
                    input: Value::Null,
                    concurrent: true,
                };
                seen.track(&call, &call.input, vec![1], text, None);
            }
            assert!(seen.0.iter().all(|e| !e.visible));
            seen.observe(&[row]);
            assert_eq!(seen.0.len(), 1);
            assert!(seen.0[0].visible);
            seen.observe(&[json!({"role":"user","content":"summary"})]);
            assert!(seen.0.is_empty());
        }
    }

    // No historical per-call digest is available. Measure formatting alone,
    // without inferring any file versions or sending content to a provider.
    #[test]
    #[ignore = "requires DCL_REPLAY_DB pointing to a local session shard"]
    fn replay_output_sizes() -> anyhow::Result<()> {
        use super::super::TokenCounter;
        let db = rusqlite::Connection::open_with_flags(
            std::env::var("DCL_REPLAY_DB")?,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let mut stmt=db.prepare("SELECT c.name,c.input,c.output,coalesce(s.output,c.output),c.is_error
          FROM deepseek_code_tool_calls c LEFT JOIN deepseek_code_tool_sent_outputs s ON s.tool_call_id=c.id
          LEFT JOIN deepseek_code_tool_call_origins r ON r.tool_call_id=c.id
          WHERE r.parent_tool_call_id IS NULL AND c.name IN ('Read','Bash') AND c.output IS NOT NULL AND c.model_output IS NULL")?;
        let mut rows = stmt.query([])?;
        let mut stats = [[0u64; 4]; 2];
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            let input: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
            let raw: String = row.get(2)?;
            let old: String = row.get(3)?;
            let failed: bool = row.get(4)?;
            let next = (|| -> Option<String> {
                if name == "Read" {
                    return (!failed)
                        .then(|| read_compact::compact(&input, &raw, &[], true, false))
                        .flatten();
                }
                let command = input["command"].as_str()?;
                let mut result: Value = serde_json::from_str(&raw).ok()?;
                if ["backgrounded", "stdout_truncated", "stderr_truncated"]
                    .iter()
                    .any(|k| result[*k] == true)
                {
                    return None;
                }
                let mut changed = false;
                for key in ["stdout", "stderr"] {
                    if let Some(new) = result[key]
                        .as_str()
                        .and_then(|s| bash_compact::compact(command, s, true, true))
                    {
                        result[key] = new.into();
                        changed = true;
                    }
                }
                if !changed {
                    return None;
                }
                let text = model_output::render("Bash", &result.to_string(), None);
                let size = text.len() + 160; // estimated recovery note
                (size <= crate::performance::MODEL_TOOL_OUTPUT_BYTES && size < old.len())
                    .then(|| text + &" ".repeat(160))
            })();
            let stat = &mut stats[usize::from(name == "Bash")];
            stat[0] += 1;
            stat[1] += u64::from(next.is_some());
            stat[2] += TokenCounter::estimate_text(&old);
            stat[3] += TokenCounter::estimate_text(next.as_deref().unwrap_or(&old));
        }
        eprintln!("Read, Bash [calls, changed, before, after]: {stats:?}");
        Ok(())
    }
}
