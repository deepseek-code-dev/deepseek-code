//! Detect runaway formatting without counting whitespace in file contents or patches.
use serde_json::Value;
use std::collections::BTreeMap;

const LIMIT: usize = 1024;
pub(super) const ERROR: &str =
    "Excessive whitespace outside a tool argument JSON string. No tools from this response ran.";
pub(super) const RESUME: &str = "Tool generation stopped due to excessive whitespace outside JSON strings. No tools from that response ran. Reissue the needed calls from the beginning using compact JSON, preserving string contents. Do not repeat delivered text.";

#[derive(Debug, thiserror::Error)]
#[error("{ERROR}")]
pub(super) struct ExcessWhitespace;

#[derive(Default)]
struct Scanner {
    quoted: bool,
    escaped: bool,
    run: usize,
}

impl Scanner {
    fn structural_space(&mut self, byte: u8) -> bool {
        if self.quoted {
            if self.escaped {
                self.escaped = false;
            } else if byte == b'\\' {
                self.escaped = true;
            } else if byte == b'"' {
                self.quoted = false;
            }
        } else if byte == b'"' {
            self.quoted = true;
        } else {
            return matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
        }
        false
    }

    fn check(&mut self, fragment: &str) -> Result<(), ExcessWhitespace> {
        for byte in fragment.bytes() {
            if self.structural_space(byte) {
                self.run += 1;
                if self.run >= LIMIT {
                    return Err(ExcessWhitespace);
                }
            } else {
                self.run = 0;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Guard {
    indices: BTreeMap<u64, Scanner>,
    items: BTreeMap<String, Scanner>,
}

impl Guard {
    pub(super) fn delta(&mut self, index: u64, fragment: &str) -> Result<(), ExcessWhitespace> {
        self.indices.entry(index).or_default().check(fragment)
    }

    pub(super) fn responses(&mut self, event: &Value) -> Result<(), ExcessWhitespace> {
        // Snapshots repeat the arguments, so never append them to a partial string.
        let check = |args: &Value| Scanner::default().check(args.as_str().unwrap_or_default());
        match event["type"].as_str() {
            Some("response.function_call_arguments.delta") => {
                let part = event["delta"].as_str().unwrap_or_default();
                if let Some(index) = event["output_index"].as_u64() {
                    self.delta(index, part)?;
                } else if let Some(id) = event["item_id"].as_str() {
                    self.items.entry(id.to_owned()).or_default().check(part)?;
                } else {
                    self.delta(0, part)?;
                }
            }
            Some("response.function_call_arguments.done") => check(&event["arguments"])?,
            Some("response.output_item.added" | "response.output_item.done")
                if event["item"]["type"] == "function_call" =>
            {
                check(&event["item"]["arguments"])?;
            }
            Some("response.completed" | "response.incomplete") => {
                for item in event["response"]["output"].as_array().into_iter().flatten() {
                    if item["type"] == "function_call" {
                        check(&item["arguments"])?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Only edit the outgoing copy. Keep ordering, duplicate keys, numeric spellings
/// and escapes byte-for-byte; don't repair malformed JSON into a different call.
pub(super) fn normalize(arguments: &mut Value) {
    let Some(raw) = arguments.as_str().filter(|raw| raw.len() >= LIMIT) else {
        return;
    };
    if Scanner::default().check(raw).is_ok()
        || serde_json::from_str::<serde::de::IgnoredAny>(raw).is_err()
    {
        return;
    }
    let mut scanner = Scanner::default();
    if let Value::String(raw) = arguments {
        raw.retain(|ch| !ch.is_ascii() || !scanner.structural_space(ch as u8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_json_tracks_escapes_and_parallel_calls_across_deltas() {
        let mut guard = Guard::default();
        guard.delta(0, "{\"text\":\"abc\\").unwrap();
        guard.delta(1, &" ".repeat(LIMIT - 1)).unwrap();
        guard.delta(0, "\"").unwrap();
        guard.delta(0, &" ".repeat(LIMIT * 2)).unwrap();
        guard.delta(0, "\\").unwrap();
        guard.delta(0, "\\\"}").unwrap();
        assert!(guard.delta(1, "\n").is_err());
        assert!(guard.delta(0, &"\t\r".repeat(LIMIT / 2)).is_err());
    }

    #[test]
    fn tool_json_responses_separates_interleaved_items_without_output_indices() {
        let mut guard = Guard::default();
        let part = |id, text: &str| json!({"type":"response.function_call_arguments.delta","item_id":id,"delta":text});
        guard.responses(&part("a", "{\"text\":\"")).unwrap();
        guard.responses(&part("b", &" ".repeat(LIMIT - 1))).unwrap();
        guard.responses(&part("a", &" ".repeat(LIMIT))).unwrap();
        assert!(guard.responses(&part("b", "\t")).is_err());
    }

    #[test]
    fn tool_json_replay_preserves_strings_numbers_and_ordinary_formatting() {
        let spaces = " ".repeat(LIMIT);
        let raw = format!(r#"{{{spaces}"z":1e-5, "a":"\"{spaces}\\", "z": 2}}"#);
        let mut copy = json!(raw);
        normalize(&mut copy);
        assert_eq!(copy, format!(r#"{{"z":1e-5,"a":"\"{spaces}\\","z":2}}"#));
        for original in [
            format!(r#"{{ "a": "{spaces}" }}"#),
            format!("{{{spaces}\"a\":"),
        ] {
            let mut copy = json!(original);
            normalize(&mut copy);
            assert_eq!(copy, original);
        }
    }
}
