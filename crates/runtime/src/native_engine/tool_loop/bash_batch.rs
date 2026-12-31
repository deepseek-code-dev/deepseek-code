//! One provider call, with ordinary admission and hooks for each Bash command.
use super::*;
use crate::tools::background_shell::BATCH_ENTRY;

const OPTIONS: &[&str] = &["description", "shell", "timeout", "force"];

fn valid_timeout(input: &Value) -> bool {
    input.get("timeout").is_none_or(|value| {
        value
            .as_f64()
            .is_some_and(|ms| (1.0..=600_000.0).contains(&ms))
    })
}

pub(super) fn valid_entry(input: &Value) -> bool {
    input.as_object().is_some_and(|map| {
        map.keys()
            .all(|key| matches!(key.as_str(), "command" | "cwd") || OPTIONS.contains(&key.as_str()))
            && valid_timeout(input)
            && ["command", "cwd"]
                .iter()
                .all(|key| input[*key].as_str().is_some_and(|s| !s.trim().is_empty()))
    })
}

fn entries(input: &Value, cwd: &str, id: &str) -> Result<Vec<PendingToolCall>> {
    for (key, value) in input.as_object().context("Expected Bash arguments")? {
        // Saying that the batch runs in the foreground is not a conflict.
        let foreground = key == "run_in_background" && value == false;
        anyhow::ensure!(
            key == "commands" || foreground || OPTIONS.contains(&key.as_str()),
            "Cannot combine commands with {key}; put cwd on each entry"
        );
    }
    anyhow::ensure!(
        valid_timeout(input),
        "Bash batch timeout must be 1–600000 ms"
    );
    let items = input["commands"]
        .as_array()
        .filter(|v| (1..=8).contains(&v.len()))
        .context("commands requires 1–8 entries")?;
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let mut entry = item.clone();
            let fields = entry
                .as_object_mut()
                .context("Expected {command, cwd?, timeout?} entries")?;
            anyhow::ensure!(
                fields
                    .keys()
                    .all(|k| matches!(k.as_str(), "command" | "cwd" | "timeout")),
                "commands[{}] only accepts command, cwd and timeout",
                i
            );
            fields.entry("cwd").or_insert_with(|| json!(cwd));
            for &key in OPTIONS {
                if let Some(option) = input.get(key) {
                    fields.entry(key).or_insert_with(|| option.clone());
                }
            }
            anyhow::ensure!(
                valid_entry(&entry),
                "Invalid command, cwd or timeout (1–600000 ms) at commands[{}]",
                i
            );
            Ok(PendingToolCall {
                name: "Bash".into(),
                input: entry,
                id: format!("{id}:{}", i + 1),
                provider_id: id.into(),
                concurrent: false,
            })
        })
        .collect()
}

// Non-zero exits have an Error: prefix; hook diagnostics may follow the JSON.
fn row(output: &str, failed: bool, ms: u64) -> Value {
    let text = output.strip_prefix("Error: ").unwrap_or(output);
    let text = text
        .strip_prefix('[')
        .and_then(|s| s.split_once("] "))
        .map_or(text, |(_, s)| s);
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<Value>();
    let mut result = match stream.next() {
        Some(Ok(mut value)) if value.is_object() => {
            let note = text[stream.byte_offset()..].trim();
            if !note.is_empty() {
                value["hook_context"] = json!(note);
            }
            value
        }
        _ if failed => json!({"error":output}),
        _ => json!({"stdout":output}),
    };
    result["ok"] = json!(!failed);
    result["duration_ms"] = json!(ms);
    result
}

impl ToolLoopExecutor {
    pub(super) async fn bash_commands(
        &mut self,
        input: &Value,
        id: &str,
    ) -> Result<(Value, String, bool)> {
        let cwd = if self.remote.is_some() {
            ".".into()
        } else {
            self.shell_result_cwd()
        };
        let calls = entries(input, &cwd, id)?;
        // Entries can overlap, so their changes are reported once for the call.
        let inputs: Vec<_> = calls.iter().map(|call| &call.input).collect();
        let before = self.files_before("Bash", &inputs).await;
        let results = BATCH_ENTRY
            .scope((), Box::pin(self.run_parallel_calls(&calls, true)))
            .await;
        let mut actual = input.clone();
        let mut rows = Vec::with_capacity(results.len());
        for (i, ((entry, output, failed), time)) in results.into_iter().enumerate() {
            actual["commands"][i]["command"] = entry["command"].clone();
            if actual["commands"][i].get("cwd").is_some() || entry["cwd"] != cwd {
                actual["commands"][i]["cwd"] = entry["cwd"].clone();
            }
            rows.push(row(&output, failed, time.elapsed.as_millis() as u64));
        }
        let failures = rows.iter().filter(|row| row["ok"] == false).count();
        let mut result = json!({"results":rows,"failed":failures,"success":failures==0});
        if let Some(changes) = self.file_changes(before, &result).await {
            result[crate::services::observed_changes::FIELD] = changes;
        }
        crate::tools::login_links::scrub_value(&mut result);
        let mut result = result.to_string();
        // A literal from one entry can be echoed in another entry's output.
        crate::tools::bash_credentials::completed(&mut actual, &mut result);
        // As with batch Read, successful entries remain available to scripts.
        Ok((actual, result, failures == calls.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_batch_may_say_that_it_runs_in_the_foreground() {
        let batch = |background: bool| json!({"commands": [{"command": "true"}], "run_in_background": background});
        assert_eq!(entries(&batch(false), "/w", "id").unwrap().len(), 1);
        let error = entries(&batch(true), "/w", "id").err().unwrap().to_string();
        assert!(error.contains("run_in_background"), "{error}");
    }
}
