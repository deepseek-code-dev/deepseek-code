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

/// Whether the latest instructions the host attached turned the mode on.
fn latest<'a>(entries: impl DoubleEndedIterator<Item = &'a Entry>) -> Option<bool> {
    entries.rev().find_map(|entry| {
        let block = entry.blocks.iter().rev().find(|b| b.starts_with(OPEN))?;
        Some(*block != reminder(false))
    })
}

/// What to attach to the next user message, if the mode changed since the last one.
pub(crate) fn change(entries: &[Entry], enabled: bool) -> Option<String> {
    let announced = latest(entries.iter()) == Some(true);
    (announced != enabled).then(|| reminder(enabled))
}

/// The instructions again, once compaction has removed the message that carried them.
///
/// They lead the conversation, so only compaction may change them: what counts is
/// the latest change that left the window. A change still in the window speaks
/// for itself, later in the conversation.
pub(crate) fn compacted(entries: &[Entry], messages: &[Value]) -> Option<String> {
    let present: std::collections::HashSet<_> = locate(messages).into_iter().flatten().collect();
    let gone = entries
        .iter()
        .filter(|entry| !present.contains(&(entry.key.clone(), entry.occurrence)));
    (latest(gone) == Some(true)).then(|| reminder(true))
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
        // Turning the mode off later must not rewrite the start of the prompt.
        assert_eq!(compacted(&entries, &summary), Some(on.clone()));
        assert_eq!(compacted(&entries, &[]), None);
        assert_eq!(change(&entries, true), Some(on));
    }
}
