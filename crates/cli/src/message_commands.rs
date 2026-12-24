//! Local, explicitly confirmed edits of persisted history. Never select by a
//! display index after returning from the picker: the session may have changed.
use crate::session::Session;
use crate::terminal::picker::{self, Entry, Picker};
use anyhow::{bail, ensure, Context, Result};
use deepseek_code_core::db::message_repo::MessageRow;
use std::path::PathBuf;

fn preview(text: &str) -> String {
    let mut chars = text.chars().take(161);
    let prefix: String = chars
        .by_ref()
        .take(160)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut line = prefix.split_whitespace().collect::<Vec<_>>().join(" ");
    if chars.next().is_some() {
        line.push('…');
    } else if line.is_empty() {
        line.push_str("(no message text)");
    }
    line
}

fn entry(row: &MessageRow, archived: bool) -> Entry {
    let bytes = row.content.len();
    let size = if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    };
    let state = if archived {
        " · before compaction"
    } else {
        ""
    };
    Entry {
        title: format!("{} · {size} · {}{state}", row.role, row.created_at),
        detail: preview(&row.content),
    }
}

pub(crate) fn handle(
    session: &Session,
    argument: &str,
    state: &mut picker::PickerState,
    deleted: bool,
) -> Result<Option<PathBuf>> {
    let args = argument.split_whitespace().collect::<Vec<_>>();
    let interactive = picker::available();
    let target = match args.as_slice() {
        [] | ["list"] | ["largest"] => None,
        ["delete", id] => {
            ensure!(interactive, "Deletion requires terminal confirmation.");
            Some(*id)
        }
        _ => bail!("Usage: /messages [largest|list|delete ID]"),
    };
    let shard = session.selected_session()?;
    let mut rows = shard.repository().messages()?;
    let boundary = rows
        .iter()
        .rev()
        .find(|m| m.is_compact_boundary)
        .map(|m| m.sort_order);
    rows.retain(|m| {
        !m.id.is_empty()
            && !m.is_compact_boundary
            && matches!(m.role.as_str(), "user" | "assistant")
    });
    if rows.is_empty() && !deleted {
        command_eprintln!("No saved messages to delete.");
        return Ok(None);
    }
    rows.reverse();
    let largest = args == ["largest"];
    if largest {
        rows.sort_by_key(|m| std::cmp::Reverse(m.content.len()));
    }
    let entries: Vec<_> = rows
        .iter()
        .map(|m| entry(m, boundary.is_some_and(|b| m.sort_order < b)))
        .collect();
    if !interactive || args == ["list"] {
        for (row, item) in rows.iter().zip(&entries) {
            command_println!("{}  {}  {}", row.id, item.title, item.detail);
        }
        return Ok(None);
    }
    let _menus = picker::Group::enter();
    let index = if let Some(id) = target {
        rows.iter()
            .position(|m| m.id == id)
            .context("No such message in this session")?
    } else {
        let picker = Picker {
            heading: if deleted {
                "Messages · Message deleted"
            } else {
                "Messages"
            },
            subtitle: Some(if rows.is_empty() {
                "No saved messages left · Esc to exit"
            } else if largest {
                "Largest text first · excludes tool results"
            } else {
                "Newest first · /messages largest sorts by text size"
            }),
            entries: &entries,
            search: true,
            hint: if cfg!(target_os = "macos") {
                "Type to filter · ⌃D or Enter to review deletion · Esc to cancel"
            } else {
                "Type to filter · Ctrl+D or Enter to review deletion · Esc to cancel"
            },
            selected: state.selected,
        };
        let Some(index) = picker.run_message_list(state)? else {
            return Ok(None);
        };
        index
    };
    let row = &rows[index];
    let mut subtitle = format!(
        "{}\n{}\nA backup will be saved. Other messages and workspace files stay intact.",
        entries[index].title, entries[index].detail
    );
    if row.role == "assistant" {
        subtitle.push_str("\nLinked tool calls, results and their inputs will also be removed.");
    }
    if boundary.is_some_and(|b| row.sort_order < b) {
        subtitle
            .push_str("\nLater summaries will be removed. Older messages may become active again.");
    }
    let choices = ["Cancel", "Delete message"].map(|title| Entry {
        title: title.into(),
        detail: String::new(),
    });
    let confirm = Picker {
        heading: "Delete this message?",
        subtitle: Some(&subtitle),
        entries: &choices,
        search: false,
        hint: "↑/↓ to select · Enter to confirm · Esc to cancel",
        selected: 0,
    };
    if confirm.run()? != Some(1) {
        return Ok(None);
    }
    let backup = shard.delete_history_message(&row.id)?;
    Ok(Some(backup))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_spacing_keeps_selected_preview_and_wrapped_hint_visible() {
        let entries = ["one", "two", "three"].map(|text| Entry {
            title: "user".into(),
            detail: text.into(),
        });
        for heading in ["Messages", "Messages · Message deleted"] {
            let picker = Picker {
                heading,
                subtitle: Some("Newest first"),
                entries: &entries,
                search: true,
                hint: "Type to filter · Ctrl+D or Enter to review deletion · Esc to cancel",
                selected: 2,
            };
            let (lines, _) = picker.render_lines(2, "", 40, 11, false);
            assert!(lines.len() <= 11);
            assert_eq!(lines[5].0.trim(), "❯ user");
            assert_eq!(lines[6].0.trim(), "three");
            assert!(lines[7].0.is_empty());
            assert!(lines.last().unwrap().0.contains("Esc to cancel"));
        }
    }

    #[test]
    fn message_preview_is_bounded_and_single_line() {
        let line = preview(&format!("前\n\t后\x1b[2J{}", "中".repeat(228_000)));
        assert!(line.starts_with("前 后"));
        assert!(line.ends_with('…') && line.chars().count() <= 161);
        assert!(!line.chars().any(char::is_control));
        assert_eq!(preview(""), "(no message text)");
    }
}
