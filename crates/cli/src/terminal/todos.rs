//! The session checklist pinned to the activity line and the closing turn footer.
use super::change_view;
use super::input::editor::{clipped, DisplayLine, TextStyle};
use serde_json::Value;

pub(crate) fn from_tool(
    name: &str,
    input: &Value,
    output: &str,
    failed: bool,
) -> Option<Vec<(String, String)>> {
    match name {
        "TodoWrite" if !failed => from_write(input, output),
        // A later command can fail after dc-todo-write committed successfully.
        "Bash" => from_bash(output),
        _ => None,
    }
}

pub(super) fn from_bash(output: &str) -> Option<Vec<(String, String)>> {
    if !output.contains("\"todo_snapshot\"") {
        return None;
    }
    // Parse only the result object: hooks may append context after it.
    let body = output.strip_prefix("Error: ").unwrap_or(output);
    let result = serde_json::Deserializer::from_str(body)
        .into_iter::<Value>()
        .next()?
        .ok()?;
    items(result["todo_snapshot"].as_array()?)
}

/// A successful write replaces the whole list. An explicit [] clears it;
/// missing arguments on a mirrored tool event are not an empty list.
pub(crate) fn from_write(input: &Value, output: &str) -> Option<Vec<(String, String)>> {
    let result = serde_json::from_str::<Value>(output).ok();
    let todos = result
        .as_ref()
        .and_then(|v| v["todos"].as_array())
        .or_else(|| input["todos"].as_array())?;
    items(todos)
}

fn items(todos: &[Value]) -> Option<Vec<(String, String)>> {
    todos
        .iter()
        .map(|item| {
            Some((
                item["content"].as_str()?.to_owned(),
                item["status"].as_str()?.to_owned(),
            ))
        })
        .collect()
}

/// Page zero is the working list. Additional pages show the original order.
#[derive(Default)]
pub(crate) struct Preview {
    page: usize,
    pages: usize,
    header: String,
}

impl Preview {
    pub(crate) fn click(&mut self, screen: &[String], row: u16) -> bool {
        if self.header.is_empty()
            || !screen.get(row as usize).is_some_and(|line| {
                super::markdown::plain_rendered(line).trim_end() == self.header.trim_end()
            })
        {
            return false;
        }
        self.page = (self.page + 1) % (self.pages + 1);
        true
    }

    pub(crate) fn render(
        &mut self,
        todos: &[(String, String)],
        width: usize,
        budget: usize,
        spacer: bool,
    ) -> Vec<DisplayLine> {
        self.header.clear();
        let capacity = budget.saturating_sub(1);
        let completed = todos.iter().filter(|(_, s)| s == "completed").count();
        let summary = capacity.min(12);
        let overflow =
            capacity > 0 && (todos.len() > summary || completed > 5) && completed < todos.len();
        self.pages = if overflow {
            todos.len().div_ceil(capacity)
        } else {
            0
        };
        self.page = self.page.min(self.pages);
        let mut rows = if !overflow {
            pinned_rows(todos, width, budget)
        } else {
            let current = todos.iter().filter(|(_, s)| s == "in_progress").count();
            let pending = todos.len() - completed - current;
            let hint = if self.page == 0 {
                "click to expand".to_owned()
            } else if self.page == self.pages {
                "click to collapse".to_owned()
            } else {
                format!("{}/{} · click for next", self.page, self.pages)
            };
            let title = format!(
                "Todos ({completed} completed, {current} in progress, {pending} to do) · {hint}"
            );
            self.header = if title.len() > width {
                clipped(
                    &format!(
                        "Todos · {hint} · {completed} done, {} open",
                        current + pending
                    ),
                    width,
                )
            } else {
                title
            };
            let mut rows = vec![(self.header.clone(), TextStyle::Accent)];
            if self.page == 0 {
                let open = todos
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, s))| s != "completed");
                let mut items = open.collect::<Vec<_>>();
                if items.len() > summary {
                    items.sort_by_key(|(_, (_, s))| s != "in_progress");
                }
                rows.extend(
                    items
                        .into_iter()
                        .take(summary)
                        .map(|(i, item)| item_row(i, item, width)),
                );
            } else {
                rows.extend(
                    todos
                        .iter()
                        .enumerate()
                        .skip((self.page - 1) * capacity)
                        .take(capacity)
                        .map(|(i, item)| item_row(i, item, width)),
                );
            }
            rows
        };
        if spacer && !rows.is_empty() && rows.len() < budget {
            rows.push((String::new(), TextStyle::Plain));
        }
        rows
    }
}

pub(crate) fn pinned_rows(
    todos: &[(String, String)],
    width: usize,
    budget: usize,
) -> Vec<DisplayLine> {
    if todos.is_empty() || budget == 0 {
        return Vec::new();
    }
    let completed = todos.iter().filter(|(_, s)| s == "completed").count();
    if completed == todos.len() {
        return Vec::new();
    }
    let current = todos.iter().filter(|(_, s)| s == "in_progress").count();
    let pending = todos.len() - completed - current;
    let title = format!("Todos ({completed} completed, {current} in progress, {pending} to do)");
    let mut rows = vec![(clipped(&title, width), TextStyle::Accent)];
    rows.extend(
        todos
            .iter()
            .enumerate()
            .filter(|(_, (_, status))| completed <= 5 || status != "completed")
            .take(budget - 1)
            .map(|(i, item)| item_row(i, item, width)),
    );
    rows
}

fn item_row(index: usize, (text, status): &(String, String), width: usize) -> DisplayLine {
    let (mark, style) = match status.as_str() {
        "completed" => ("[x]", TextStyle::Muted),
        "in_progress" => ("[~]", TextStyle::Selected),
        _ => ("[ ]", TextStyle::Plain),
    };
    (
        clipped(&format!("{mark}  #{}  {text}", index + 1), width),
        style,
    )
}

#[cfg(test)]
pub(crate) fn turn_footer(
    todos: &[(String, String)],
    width: usize,
    status: &str,
) -> Vec<change_view::Line> {
    let mut lines = footer_items(todos, width);
    lines.extend(footer_status(status, width));
    lines
}

pub(crate) fn footer_items(todos: &[(String, String)], width: usize) -> Vec<change_view::Line> {
    pinned_rows(todos, width, usize::MAX)
        .into_iter()
        .map(|(text, style)| match style {
            TextStyle::Muted => change_view::muted(&text),
            // The terminal's own foreground, readable on any background.
            _ => change_view::styled(&text, change_view::Style::TerminalDefault),
        })
        .collect()
}

pub(crate) fn footer_status(status: &str, width: usize) -> Vec<change_view::Line> {
    http_error_box(status, width).unwrap_or_else(|| vec![change_view::muted(status)])
}

/// Keep the saved one-line completion format so old and new turns can be
/// rendered at the current terminal width, including after /resume.
fn http_error_box(status: &str, width: usize) -> Option<Vec<change_view::Line>> {
    use unicode_width::UnicodeWidthStr;

    let (elapsed, error) = status.split_once(" · ")?;
    let code = error.strip_prefix("HTTP ")?.get(..3)?.parse::<u16>().ok()?;
    if !(400..=599).contains(&code) {
        return None;
    }
    let (description, task) = error.rsplit_once(". Details: /tasks show ")?;
    if width < 12 {
        return Some(vec![change_view::muted(&format!(
            "{elapsed} · Failed {error}"
        ))]);
    }
    // The worker appends the provider code and reason after the original summary.
    let summary = description.split(" · ").next()?;
    let inner = width.min(88) - 4;
    let mut lines = vec![
        change_view::muted(&format!(
            "{elapsed} · Failed {summary}. Details: /tasks show {task}"
        )),
        change_view::failure(&format!("╭─ Error {}╮", "─".repeat(inner - 6))),
    ];
    for text in description.split(" · ") {
        for row in super::picker::wrap_words(text, inner) {
            let pad = " ".repeat(inner.saturating_sub(row.width()));
            lines.push(change_view::failure(&format!("│ {row}{pad} │")));
        }
    }
    lines.push(change_view::failure(&format!(
        "╰{}╯",
        "─".repeat(inner + 2)
    )));
    Some(lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mirrored_write_uses_the_recorded_result_and_distinguishes_missing_from_empty() {
        let input = json!({"todos": [{"content":"old", "status":"pending"}]});
        let done = json!({"todos": [{"content":"new", "status":"completed"}]});
        assert_eq!(
            from_write(&input, &done.to_string()),
            Some(vec![("new".into(), "completed".into())])
        );
        assert_eq!(
            from_write(&input, "ok"),
            Some(vec![("old".into(), "pending".into())])
        );
        assert_eq!(from_write(&input, r#"{"todos":[]}"#), Some(vec![]));
        assert_eq!(from_write(&json!({}), "ok"), None);
    }

    #[test]
    fn bash_todo_receipts_replace_or_clear_even_if_a_later_command_failed() {
        let input = json!({"command":"dc-todo-write --clear", "todos":[]});
        let fake = json!({"stdout":r#"{"todo_snapshot":[]}"#}).to_string();
        assert_eq!(from_tool("Bash", &input, &fake, false), None);
        assert_eq!(from_tool("Bash", &input, "No todos.", true), None);
        assert_eq!(from_tool("TodoWrite", &input, "Error", true), None);
        assert_eq!(from_bash(r#"{"todo_snapshot":[{}]}"#), None);
        let output = r#"{"todo_snapshot":[{"content":"test","status":"in_progress"}]}"#;
        assert_eq!(
            from_tool("Bash", &input, output, false),
            Some(vec![("test".into(), "in_progress".into())])
        );
        let error = "Error: {\"todo_snapshot\":[],\"exit_code\":1}\nhook context";
        assert_eq!(from_tool("Bash", &input, error, true), Some(vec![]));
    }

    #[test]
    fn footer_folds_more_than_five_completed_without_renumbering() {
        for done in [5, 6, 21] {
            let mut todos = vec![("done".into(), "completed".into()); done];
            todos.push(("current".into(), "in_progress".into()));
            todos.push(("later".into(), "pending".into()));
            todos.push(("last".into(), "pending".into()));
            let text = change_view::plain(&turn_footer(&todos, 100, "finished"));
            assert_eq!(text.matches("[x]").count(), if done == 5 { 5 } else { 0 });
            assert!(text.contains(&format!("{done} completed, 1 in progress, 2 to do")));
            assert!(text.contains(&format!("#{}  current", done + 1)));
            assert!(text.contains(&format!("#{}  last", done + 3)));
            assert!(!text.contains("click to expand"));
        }
    }

    #[test]
    fn title_and_unfinished_items_use_the_terminal_foreground() {
        let todos =
            ["completed", "in_progress", "pending"].map(|status| (status.into(), status.into()));
        let lines = turn_footer(&todos, 80, "done");
        for line in [&lines[0], &lines[2], &lines[3]] {
            assert!(line
                .0
                .iter()
                .all(|span| matches!(span.style, change_view::Style::TerminalDefault)));
        }
    }

    #[test]
    fn http_error_box_keeps_the_task_command_only_on_the_elapsed_line() {
        use unicode_width::UnicodeWidthStr;
        let id = "94727627-adc5-474f-9650-8143c8a6741f";
        let status = format!("✻ Crafted for 3s · HTTP 400 (opencode.ai). Details: /tasks show {id} 12:01 AM · 1 shell still running");
        let todos = [("test".into(), "in_progress".into())];
        for width in [24, 60, 80, 160] {
            let lines = turn_footer(&todos, width, &status);
            let text = change_view::plain(&lines);
            let rows: Vec<_> = text.lines().collect();
            assert!(rows[1].contains("test"));
            assert_eq!(rows[2], status.replacen("HTTP 400", "Failed HTTP 400", 1));
            assert!(rows[3].starts_with("╭─ Error"), "{text}");
            assert!(rows.last().unwrap().ends_with('╯'));
            assert!(rows[3..]
                .iter()
                .all(|row| row.width() == rows[3].width() && row.width() <= width));
            assert!(lines[3..]
                .iter()
                .all(|line| matches!(line.0[0].style, change_view::Style::Failure)));
            let body = rows[3..].join("\n");
            assert!(body.contains("HTTP 400") && body.contains("opencode.ai"));
            assert!(!body.contains("/tasks") && !body.contains(id));
        }
    }

    #[test]
    fn http_error_box_keeps_provider_details_out_of_the_summary() {
        let status = "✻ Crafted for 3s · HTTP 400 (opencode.ai) · invalid_request_error · All providers for this model train on request data. Details: /tasks show task-id 12:01 AM";
        let text = change_view::plain(&turn_footer(&[], 80, status));
        let (summary, body) = text.split_once('\n').unwrap();
        assert_eq!(summary, "✻ Crafted for 3s · Failed HTTP 400 (opencode.ai). Details: /tasks show task-id 12:01 AM");
        assert!(body.contains("invalid_request_error") && body.contains("train on request data"));
        assert!(!body.contains("/tasks") && !body.contains("task-id"));
        assert_eq!(
            change_view::plain(&turn_footer(&[], 10, status)),
            status.replacen("HTTP 400", "Failed HTTP 400", 1)
        );
    }

    #[test]
    fn http_error_box_leaves_non_http_completions_alone() {
        for status in [
            "✻ Worked for 1s · done 1:20 PM",
            "✻ Worked for 1s · Request failed. Details: /tasks show id 1:20 PM",
            "✻ Worked for 1s · detached - worker continues 1:20 PM",
            "✻ Worked for 1s · HTTP 200. Details: /tasks show id 1:20 PM",
        ] {
            assert_eq!(change_view::plain(&turn_footer(&[], 80, status)), status);
        }
    }

    #[test]
    fn legacy_completed_list_and_empty_list_add_no_footer_rows() {
        let status = "✻ Sautéed for 43s · done 11:16 PM";
        let todos = vec![
            ("发送原文".into(), "completed".into()),
            ("核对状态".into(), "completed".into()),
        ];
        assert_eq!(change_view::plain(&turn_footer(&todos, 80, status)), status);
        assert_eq!(change_view::plain(&turn_footer(&[], 80, status)), status);
    }
}
