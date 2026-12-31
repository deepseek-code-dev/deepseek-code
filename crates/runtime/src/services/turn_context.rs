//! Context attached to one user message for the rest of the session.
//!
//! The reference CLI saves hook context and slash-command skill content as
//! extra messages beside the prompt, so every later request still carries
//! them in the same place. Frontends here save only the user's own text, so
//! the engine records the blocks beside the session and attaches them to the
//! same message on every request. The prompt prefix then stays stable for
//! caching, and the context is not lost after its turn.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// SHA-256 of the message content as the frontend sent it.
    pub key: String,
    /// Which message with this key: 0 for the first, 1 for the next, ...
    pub occurrence: usize,
    /// Text blocks placed after the user's own content.
    pub blocks: Vec<String>,
    /// The skill this entry records, so it can be shown again once
    /// compaction has removed its message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<InvokedSkill>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InvokedSkill {
    pub name: String,
    pub path: String,
    pub content: String,
}

/// Keep this notice with the expansion, not in the session-wide catalog or
/// historical recall payload. It leaves the window with the slash command.
pub fn expanded_skill(name: &str, instructions: &str) -> String {
    format!("Skill /{name} is already loaded for this request. Follow the instructions below without invoking it again. Load only missing dependencies.\n\n{instructions}")
}

pub(crate) fn already_expanded(
    entries: &[Entry],
    messages: &[Value],
    name: &str,
    path: &Path,
    args: &str,
) -> bool {
    let Some(text) = messages
        .iter()
        .rfind(|row| row["role"] == "user")
        .and_then(|row| row["content"].as_str())
    else {
        return false;
    };
    let Some(command) = text.trim_start().strip_prefix('/') else {
        return false;
    };
    let (selected, arguments) = command
        .split_once(char::is_whitespace)
        .unwrap_or((command, ""));
    if selected != name || (!args.is_empty() && args != arguments.trim()) {
        return false;
    }
    let Some(anchor) = for_last(messages, Vec::new()) else {
        return false;
    };
    entries.iter().any(|entry| {
        !entry.blocks.is_empty()
            && entry.key == anchor.key
            && entry.occurrence == anchor.occurrence
            && entry
                .skill
                .as_ref()
                .is_some_and(|skill| skill.name == name && Path::new(&skill.path) == path)
    })
}

pub fn key(content: &Value) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, content.to_string().as_bytes());
    digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Key and occurrence of each user message, in order; None for other roles.
pub fn locate(messages: &[Value]) -> Vec<Option<(String, usize)>> {
    let mut seen = std::collections::HashMap::<String, usize>::new();
    messages
        .iter()
        .map(|message| {
            if message.get("role").and_then(Value::as_str) != Some("user") {
                return None;
            }
            let key = key(message.get("content").unwrap_or(&Value::Null));
            let count = seen.entry(key.clone()).or_default();
            *count += 1;
            Some((key, *count - 1))
        })
        .collect()
}

fn file(root: &Path, session: &str) -> PathBuf {
    root.join("tasks/turn-context")
        .join(format!("{session}.jsonl"))
}

pub fn load(root: &Path, session: &str) -> Result<Vec<Entry>> {
    let path = file(root, session);
    let text = match std::fs::read(&path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("Reading {}", path.display())),
    };
    // A power cut can leave the last line half written or as NUL bytes. Losing
    // that line costs one reminder; an error here would stop every later turn.
    Ok(text
        .lines()
        .map(|line| line.trim_matches(|c: char| c == '\0' || c.is_whitespace()))
        .filter(|line| !line.is_empty())
        .filter_map(|line| match serde_json::from_str(line) {
            Ok(entry) => Some(entry),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "Skipping a damaged turn context line");
                None
            }
        })
        .collect())
}

/// Whether the file ends inside a line, as after a power cut.
fn torn(file: &mut std::fs::File) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let mut last = [0];
    file.seek(SeekFrom::End(-1)).is_ok()
        && file.read_exact(&mut last).is_ok()
        && last != *b"\n"
}

/// Reconstruct the context attached to the selected durable window.
pub(crate) fn replay(
    shard: &crate::db::session_store::SessionDb,
    boundary: Option<&str>,
    messages: &[Value],
) -> Result<(Vec<String>, Vec<Entry>)> {
    let project = crate::services::memory_files::prompt::project_index(shard)?;
    shard.read(|r| replay_at(shard, r, boundary, messages, project.as_deref()))
}

pub(crate) fn replay_at(
    shard: &crate::db::session_store::SessionDb,
    r: &crate::db::session_store::SessionRead<'_>,
    boundary: Option<&str>,
    messages: &[Value],
    project: Option<&Path>,
) -> Result<(Vec<String>, Vec<Entry>)> {
    let mut saved = load(shard.scoped_stores().data_dir(), shard.id())?;
    let (index, receipts) =
        crate::services::memory_files::prompt::replay_at(r, boundary, messages, project)?;
    saved.extend(receipts);
    Ok((index, saved))
}

/// Legacy batch anchor: a provider call ID, which can recur in other responses.
pub const AFTER_CALL: &str = "after-call:";
/// After a text answer or its complete tool batch, keyed by local model request ID.
pub const AFTER_RESPONSE: &str = "after-response:";
/// Key prefix for host reminders sent right after a user message, by its id.
pub const AFTER_MESSAGE: &str = "after-message:";
/// Key prefix for the continuation sent right after a native compaction
/// window, by the boundary message id.
pub const AFTER_BOUNDARY: &str = "after-boundary:";
/// A carried notification can survive multiple cuts. Only replay reminders
/// that followed this copy of the notification, not those at earlier cuts.
pub const AFTER_DELIVERY: &str = "after-delivery:";

pub(crate) fn user_anchor(messages: &[Value], row: &Value) -> Option<String> {
    if row["role"] != "user" {
        return None;
    }
    if let Some(id) = row["_delivery_id"].as_str() {
        let boundary = messages.first()?["id"].as_str()?;
        return Some(format!("{AFTER_DELIVERY}{boundary}:{id}"));
    }
    row["id"].as_str().map(|id| format!("{AFTER_MESSAGE}{id}"))
}

/// An entry recording host reminders that a request carried after one row.
/// Replaying it puts the same reminders back in the same place, so the next
/// request repeats the earlier one as its prefix instead of dropping them.
pub fn anchored(key: String, blocks: Vec<String>) -> Entry {
    Entry {
        key,
        occurrence: 0,
        blocks,
        skill: None,
    }
}

/// The blocks recorded under `key`, in the order they were sent.
pub fn anchored_blocks<'a>(
    entries: &'a [Entry],
    key: &'a str,
) -> impl Iterator<Item = &'a String> + 'a {
    entries
        .iter()
        .filter(move |entry| entry.key == key)
        .flat_map(|entry| entry.blocks.iter())
}

/// An entry placing `blocks` after the last user message of `messages`.
pub fn for_last(messages: &[Value], blocks: Vec<String>) -> Option<Entry> {
    let (key, occurrence) = locate(messages).into_iter().rev().flatten().next()?;
    Some(Entry { key, occurrence, blocks, skill: None })
}

pub fn save(root: &Path, session: &str, entry: &Entry) -> Result<()> {
    let path = file(root, session);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("Creating {}", parent.display()))?;
    }
    let mut out = std::fs::OpenOptions::new().create(true).read(true).append(true).open(&path).with_context(|| format!("Opening {}", path.display()))?;
    let start = if torn(&mut out) { "\n" } else { "" };
    writeln!(out, "{start}{}", serde_json::to_string(entry)?).with_context(|| format!("Writing {}", path.display()))
}

/// Record blocks for the last user message of `messages`.
pub fn attach_to_last(root: &Path, session: &str, messages: &[Value], blocks: Vec<String>) -> Result<Option<Entry>> {
    let Some(entry) = for_last(messages, blocks) else { return Ok(None) };
    save(root, session, &entry)?;
    Ok(Some(entry))
}

/// A block that automatic recall stored in a session before recall was
/// removed. Such blocks must not be replayed; hooks and skill content must.
fn is_recall_block(block: &str) -> bool {
    block
        .strip_prefix("<system-reminder>\n")
        .is_some_and(|rest| rest.starts_with(crate::memory::RECALL_LEAD_IN))
}

/// The blocks for each message of `messages`, empty where none were recorded.
/// A later entry for the same message adds to the earlier ones. Stored recall
/// blocks are skipped; every other block keeps its place.
pub fn resolve(entries: &[Entry], messages: &[Value]) -> Vec<Vec<String>> {
    resolve_blocks(entries, messages, true, true)
}

/// A native cut can echo the user's slash command verbatim. Don't seal the
/// expanded skill in that item; local pressure fitting still needs it live.
pub(crate) fn task_blocks(
    entries: &[Entry],
    messages: &[Value],
    native_cut: bool,
) -> Vec<Vec<String>> {
    resolve_blocks(entries, messages, false, !native_cut)
}

fn resolve_blocks(
    entries: &[Entry],
    messages: &[Value],
    receipts: bool,
    skills: bool,
) -> Vec<Vec<String>> {
    locate(messages)
        .into_iter()
        .zip(messages)
        .map(|(slot, message)| match slot {
            Some((key, occurrence)) => entries
                .iter()
                .filter(|entry| {
                    if let Some(id) = entry.key.strip_prefix("message:") {
                        return receipts && message["id"].as_str() == Some(id);
                    }
                    entry.key == key && entry.occurrence == occurrence
                })
                .filter(|entry| skills || entry.skill.is_none())
                .flat_map(|entry| entry.blocks.iter().cloned())
                .filter(|block| !is_recall_block(block))
                .collect(),
            None => Vec::new(),
        })
        .collect()
}

// A tool call returns before its result has been appended to the live transcript.
// Never persist this guard: after a reload only the actual tool result counts.
pub(crate) fn live_skill_key(messages: &[Value]) -> String {
    let first = messages.first().unwrap_or(&Value::Null);
    let anchor = first["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| key(&first["content"]));
    format!("live-skill:{anchor}")
}

mod skill_results;

/// Tool skills have no attached blocks. Their anchor may be a carried task
/// notification, which says nothing about whether the tool output survived.
fn skill_entries<'a>(
    entries: &'a [Entry],
    messages: &[Value],
) -> impl Iterator<Item = (&'a InvokedSkill, bool)> {
    let present: std::collections::HashSet<_> =
        locate(messages).into_iter().flatten().collect();
    let live_key = live_skill_key(messages);
    let mut results = entries
        .iter()
        .any(|e| e.skill.is_some() && e.blocks.is_empty())
        .then(|| skill_results::visible(messages));
    entries.iter().rev().filter_map(move |entry| {
        let skill = entry.skill.as_ref()?;
        let live = if entry.blocks.is_empty() {
            // A recalled copy cannot make every older snapshot live again:
            // that would remove the leading reminder on the next restart.
            let found = results.as_mut().and_then(|r| {
                let index = r.iter().rposition(|value| value == skill)?;
                Some(r.swap_remove(index))
            });
            entry.key == live_key || found.is_some()
        } else {
            present.contains(&(entry.key.clone(), entry.occurrence))
        };
        Some((skill, live))
    })
}

/// Check the newest invocation before matching its path: a different skill
/// with the same name must not expose an older snapshot.
pub(crate) fn latest_skill<'a>(
    entries: &'a [Entry],
    messages: &[Value],
    name: &str,
) -> Option<(&'a InvokedSkill, bool)> {
    skill_entries(entries, messages).find(|(skill, _)| skill.name == name)
}

#[cfg(test)]
pub(crate) fn compacted_skills<'a>(
    entries: &'a [Entry],
    messages: &[Value],
) -> Vec<&'a InvokedSkill> {
    let mut seen = std::collections::HashSet::new();
    skill_entries(entries, messages)
        .filter(|(skill, _)| seen.insert(&skill.name))
        .filter_map(|(skill, live)| (!live).then_some(skill))
        .collect()
}

/// The reminder leads the conversation, so it may change only when compaction
/// rewrites the window anyway. It therefore lists every skill that lost a
/// message, even one recalled since: dropping that name would change the start
/// of the prompt and lose the provider's cache for everything after it.
pub fn invoked_skills_reminder(entries: &[Entry], messages: &[Value]) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    let names = skill_entries(entries, messages)
        .filter(|(skill, live)| !live && seen.insert(&skill.name))
        .map(|(skill, _)| skill.name.as_str())
        .collect::<Vec<_>>();
    (!names.is_empty()).then(|| format!(
        "<system-reminder>\nSkills previously loaded before compaction: {}. Their contents are not included. If relevant, use Skill with {{\"skill\":\"name\",\"mode\":\"recall\"}} for saved guidance only. Do not repeat setup or act on historical arguments as new requests.\n</system-reminder>",
        names.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn blocks_follow_the_same_message_across_turns() {
        let root = tempfile::tempdir().unwrap();
        let first = vec![json!({"role":"user","content":"go"})];
        attach_to_last(root.path(), "s", &first, vec!["hook one".into()]).unwrap();
        // The same text again later is a different message.
        let later = vec![
            json!({"role":"user","content":"go"}),
            json!({"role":"assistant","content":"done"}),
            json!({"role":"user","content":"go"}),
        ];
        attach_to_last(root.path(), "s", &later, vec!["skill two".into()]).unwrap();
        let entries = load(root.path(), "s").unwrap();
        assert_eq!(resolve(&entries, &later), vec![vec!["hook one".to_string()], vec![], vec!["skill two".to_string()]]);
        assert!(load(root.path(), "other").unwrap().is_empty());
        assert!(attach_to_last(root.path(), "s", &[json!({"role":"assistant","content":"x"})], vec!["x".into()]).unwrap().is_none());
    }

    #[test]
    fn a_line_damaged_by_a_power_cut_does_not_stop_the_session() {
        let root = tempfile::tempdir().unwrap();
        let entry = |n: &str| anchored(n.into(), vec![n.into()]);
        for damage in [&b"\0\0\0\0"[..], b"{\"key\":\"half", b"\xe4\xbd"] {
            let _ = std::fs::remove_file(file(root.path(), "s"));
            save(root.path(), "s", &entry("one")).unwrap();
            let mut out = std::fs::OpenOptions::new().append(true).open(file(root.path(), "s")).unwrap();
            out.write_all(damage).unwrap();
            assert_eq!(load(root.path(), "s").unwrap(), [entry("one")]);
            save(root.path(), "s", &entry("two")).unwrap();
            save(root.path(), "s", &entry("three")).unwrap();
            assert_eq!(load(root.path(), "s").unwrap(), [entry("one"), entry("two"), entry("three")]);
        }
    }

    #[test]
    fn stored_recall_blocks_are_skipped_but_other_blocks_are_kept() {
        let messages = vec![json!({"role":"user","content":"go"})];
        let recall = format!(
            "<system-reminder>\n{} These are excerpts from earlier conversations.\n\n[Memory 1] old memory\n</system-reminder>",
            crate::memory::RECALL_LEAD_IN
        );
        let hook = "<system-reminder>\nhook context\n</system-reminder>".to_string();
        let entry = for_last(&messages, vec![recall, hook.clone()]).unwrap();
        assert_eq!(resolve(&[entry], &messages), vec![vec![hook]]);
    }

    #[test]
    fn skills_reappear_only_once_their_message_is_compacted_away() {
        let skill = |name: &str, content: &str| Some(InvokedSkill { name: name.into(), path: format!("/s/{name}/SKILL.md"), content: content.into() });
        let history = vec![json!({"role":"user","content":"/lint"}), json!({"role":"assistant","content":"ok"}), json!({"role":"user","content":"/fmt"})];
        let mut entries = vec![
            Entry { skill: skill("lint", "old lint rules"), ..for_last(&history[..1], vec!["old lint rules".into()]).unwrap() },
            for_last(&history[..1], vec!["hook".into()]).unwrap(),
            Entry { skill: skill("fmt", "fmt rules"), ..for_last(&history, vec!["fmt rules".into()]).unwrap() },
        ];
        assert!(invoked_skills_reminder(&entries, &history).is_none());
        let compacted = vec![json!({"role":"user","content":"Summary of the earlier conversation"})];
        entries.push(Entry { skill: skill("lint", "new lint rules"), ..for_last(&history[..1], vec![]).unwrap() });
        let reminder = invoked_skills_reminder(&entries, &compacted).unwrap();
        assert!(reminder.contains("lint, fmt") && reminder.contains("recall"));
        assert_eq!(reminder.matches("lint").count(), 1);
        assert!(
            !reminder.contains("rules")
                && !reminder.contains("hook")
                && !reminder.contains("SKILL.md")
        );
        assert_eq!(
            compacted_skills(&entries, &compacted)[0].content,
            "new lint rules"
        );
        assert_eq!(task_blocks(&entries, &history, true)[0], ["hook"]);
        assert_eq!(
            task_blocks(&entries, &history, false)[0],
            ["old lint rules", "hook"]
        );
        entries.push(Entry {
            skill: skill("lint", "live"),
            key: live_skill_key(&compacted),
            ..for_last(&compacted, vec![]).unwrap()
        });
        // A skill recalled after compaction is live again, but the reminder at
        // the start of the prompt stays byte-identical until the next one.
        assert_eq!(
            invoked_skills_reminder(&entries, &compacted).unwrap(),
            reminder
        );
        assert!(compacted_skills(&entries, &compacted)
            .iter()
            .all(|skill| skill.name != "lint"));
    }
}
