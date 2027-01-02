//! Modes whose instructions the host sends. As in Codex, they are sent once when
//! the mode changes, not on every request, so the prompt prefix stays stable.
//! After compaction they return with the first message.
use super::turn_context::{locate, Entry};
use serde_json::Value;

pub(crate) struct Mode {
    tag: &'static str,
    instructions: &'static str,
    removal: &'static str,
}

/// Carry a task through without asking again.
pub(crate) const PERSISTENT: Mode = Mode {
    tag: "persistent_mode",
    instructions: include_str!("../prompt/persistent-mode.md"),
    removal: "Persistent mode is off. Its earlier instructions no longer apply.",
};
/// The user talks, and hears the answers.
pub(crate) const SPOKEN: Mode = Mode {
    tag: "voice_conversation",
    instructions: include_str!("../prompt/voice-conversation.md"),
    removal: "The voice conversation is over: the user types and reads again. Its earlier instructions no longer apply.",
};

impl Mode {
    fn open(&self) -> String {
        format!("<system-reminder>\n<{}>\n", self.tag)
    }

    fn reminder(&self, enabled: bool) -> String {
        let text = if enabled {
            self.instructions
        } else {
            self.removal
        };
        format!(
            "{}{}\n</{}>\n</system-reminder>",
            self.open(),
            text.trim(),
            self.tag
        )
    }

    /// Whether the latest instructions the host attached turned the mode on.
    fn latest<'a>(&self, entries: impl DoubleEndedIterator<Item = &'a Entry>) -> Option<bool> {
        let (open, off) = (self.open(), self.reminder(false));
        entries.rev().find_map(|entry| {
            let block = entry.blocks.iter().rev().find(|b| b.starts_with(&open))?;
            Some(*block != off)
        })
    }

    /// What to attach to the next user message, if the mode changed since the last one.
    pub(crate) fn change(&self, entries: &[Entry], enabled: bool) -> Option<String> {
        let announced = self.latest(entries.iter()) == Some(true);
        (announced != enabled).then(|| self.reminder(enabled))
    }
}

/// The instructions again, once compaction has removed the message that carried them.
///
/// They lead the conversation, so only compaction may change them: what counts is
/// the latest change that left the window. A change still in the window speaks
/// for itself, later in the conversation.
pub(crate) fn compacted(entries: &[Entry], messages: &[Value]) -> Option<String> {
    let present: std::collections::HashSet<_> = locate(messages).into_iter().flatten().collect();
    let gone = || {
        entries
            .iter()
            .filter(|entry| !present.contains(&(entry.key.clone(), entry.occurrence)))
    };
    let on = [PERSISTENT, SPOKEN]
        .into_iter()
        .filter(|mode| mode.latest(gone()) == Some(true));
    let blocks: Vec<_> = on.map(|mode| mode.reminder(true)).collect();
    (!blocks.is_empty()).then(|| blocks.join("\n"))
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
        assert_eq!(PERSISTENT.change(&entries, false), None);
        assert_eq!(compacted(&entries, &messages), None);

        let on = PERSISTENT.change(&entries, true).unwrap();
        assert!(on.contains("Authorization the user has given covers every step"));
        entries.push(for_last(&messages, vec![on.clone()]).unwrap());
        assert_eq!(PERSISTENT.change(&entries, true), None);
        assert_eq!(compacted(&entries, &messages), None);
        let summary = [json!({"role":"user","content":"Summary"})];
        assert_eq!(compacted(&entries, &summary), Some(on.clone()));
        assert_eq!(PERSISTENT.change(&entries, true), None);

        let off = PERSISTENT.change(&entries, false).unwrap();
        assert!(off.contains(PERSISTENT.removal));
        entries.push(for_last(&summary, vec![off]).unwrap());
        assert_eq!(PERSISTENT.change(&entries, false), None);
        // Turning the mode off later must not rewrite the start of the prompt.
        assert_eq!(compacted(&entries, &summary), Some(on.clone()));
        assert_eq!(compacted(&entries, &[]), None);
        assert_eq!(PERSISTENT.change(&entries, true), Some(on));
    }

    #[test]
    fn a_voice_conversation_is_announced_beside_persistent_mode() {
        let messages = [json!({"role":"user","content":"hello"})];
        let blocks = [PERSISTENT, SPOKEN].map(|m| m.change(&[], true).unwrap());
        let entries = [for_last(&messages, blocks.to_vec()).unwrap()];
        assert_eq!(SPOKEN.change(&entries, true), None);
        assert_eq!(PERSISTENT.change(&entries, true), None);
        assert!(SPOKEN
            .change(&entries, false)
            .unwrap()
            .contains(SPOKEN.removal));
        assert_eq!(compacted(&entries, &[]), Some(blocks.join("\n")));
    }
}
