//! Persistent mode: instructions to carry a task through without asking again.
//! As in Codex, they are sent once when the mode changes, not on every request,
//! so the prompt prefix stays stable. After compaction they return with the
//! first message.
use super::turn_context::{locate, Entry};
use serde_json::Value;

const OPEN: &str = "<system-reminder>\n<persistent_mode>\n";
const INSTRUCTIONS: &str = include_str!("../prompt/persistent-mode.md");
const REMOVAL: &str = "Persistent mode is off. Its earlier instructions no longer apply.";

fn reminder(enabled: bool) -> String {
    let text = if enabled { INSTRUCTIONS } else { REMOVAL };
    format!(
        "{OPEN}{}\n</persistent_mode>\n</system-reminder>",
        text.trim()
    )
}

/// The latest instructions the host attached, and whether they turned the mode on.
fn latest(entries: &[Entry]) -> Option<(&Entry, bool)> {
    entries.iter().rev().find_map(|entry| {
        let block = entry.blocks.iter().rev().find(|b| b.starts_with(OPEN))?;
        Some((entry, *block != reminder(false)))
    })
}

/// What to attach to the next user message, if the mode changed since the last one.
pub(crate) fn change(entries: &[Entry], enabled: bool) -> Option<String> {
    let announced = latest(entries).is_some_and(|(_, on)| on);
    (announced != enabled).then(|| reminder(enabled))
}

/// The instructions again, once compaction has removed the message that carried them.
pub(crate) fn compacted(entries: &[Entry], messages: &[Value]) -> Option<String> {
    let (entry, on) = latest(entries)?;
    let present = locate(messages)
        .into_iter()
        .flatten()
        .any(|(key, occurrence)| key == entry.key && occurrence == entry.occurrence);
    (on && !present).then(|| reminder(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::turn_context::for_last;
    use serde_json::json;

    #[test]
    fn instructions_are_sent_on_changes_and_survive_compaction() {
        let messages = [json!({"role":"user","content":"deploy it"})];
        let mut entries = vec![for_last(&messages, vec!["hook".into()]).unwrap()];
        assert_eq!(change(&entries, false), None);
        assert_eq!(compacted(&entries, &messages), None);

        let on = change(&entries, true).unwrap();
        assert!(on.contains("Authorization the user has given covers every step"));
        entries.push(for_last(&messages, vec![on.clone()]).unwrap());
        assert_eq!(change(&entries, true), None);
        assert_eq!(compacted(&entries, &messages), None);
        let summary = [json!({"role":"user","content":"Summary"})];
        assert_eq!(compacted(&entries, &summary), Some(on.clone()));
        assert_eq!(change(&entries, true), None);

        let off = change(&entries, false).unwrap();
        assert!(off.contains(REMOVAL));
        entries.push(for_last(&summary, vec![off]).unwrap());
        assert_eq!(change(&entries, false), None);
        assert_eq!(compacted(&entries, &[]), None);
        assert_eq!(change(&entries, true), Some(on));
    }
}
