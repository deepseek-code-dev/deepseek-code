use super::outcome::{pending_status, ToolOutcome};
use crate::db::session_store::settings::Microcompact;
use crate::native_engine::token_counter::TokenCounter;
use serde_json::{json, Value};
use std::path::Path;

const KEEP_RECENT: usize = 10;
pub const MICROCOMPACT_MIN_CHARS: usize = 1000;
pub const CLEARED_TOOL_RESULT: &str = "[Tool output omitted to save context. Use Read if needed.]";
const OUTPUT_FILE: &str = "\noutput_file: ";

fn output_directory(root: &Path) -> std::path::PathBuf {
    root.join("cache").join("tool-outputs")
}

pub(crate) fn cleared_result_len(root: &Path) -> usize {
    // save_output_in uses a SHA-256 hex filename. Size queries must not spill.
    let dir = output_directory(root);
    let dir_len = dunce::simplified(&dir).as_os_str().len();
    CLEARED_TOOL_RESULT.len() + OUTPUT_FILE.len() + dir_len + 1 + 64 + ".txt".len()
}

fn save_result(root: &Path, output: &str) -> Option<String> {
    let dir = output_directory(&std::path::absolute(root).ok()?);
    let path = crate::performance::save_output_in(&dir, output.as_bytes())
        .inspect_err(|e| tracing::warn!(%e, "Keeping tool result: could not save output"))
        .ok()?;
    let path = dunce::simplified(&path).to_str()?;
    Some(format!("{OUTPUT_FILE}{path}"))
}

fn is_large_tool_content(content: &Value) -> bool {
    match content {
        Value::String(text) => text.len() > MICROCOMPACT_MIN_CHARS,
        Value::Array(blocks) => {
            blocks
                .iter()
                .filter_map(|block| block["text"].as_str())
                .map(str::len)
                .sum::<usize>()
                > MICROCOMPACT_MIN_CHARS
                || blocks.iter().any(|block| block["type"] == "image")
        }
        _ => false,
    }
}

fn clear_result(content: &mut Value, root: &Path) -> bool {
    if !is_large_tool_content(content) {
        return true;
    }
    // Preserve text verbatim, and keep structured blocks (including images) lossless.
    let saved = match content.as_str() {
        Some(text) => save_result(root, text),
        None => save_result(root, &content.to_string()),
    };
    let Some(note) = saved else {
        return false;
    };
    *content = format!("{CLEARED_TOOL_RESULT}{note}").into();
    true
}

pub fn clear_tool_results(messages: &mut [Value]) {
    if let Ok(root) = crate::runtime::resolve_default_data_dir() {
        clear_tool_result_slots(messages, usize::MAX, &root);
    }
}

fn count_tool_result_slots(messages: &[Value]) -> usize {
    let mut slots = 0usize;
    for message in messages {
        if message["role"] == "tool" {
            slots += 1;
        }
        if let Some(blocks) = message["content"].as_array() {
            slots += blocks
                .iter()
                .filter(|block| block["type"] == "tool_result")
                .count();
        }
    }
    slots
}

/// Clears large tool results in the earliest `limit` tool-result entries across
/// both OpenAI (`role: "tool"`) and Anthropic (`tool_result` content blocks),
/// so a long single-turn Anthropic tool loop can clear older results even when
/// all tool calls share a single replayed `user` message.
fn clear_tool_result_slots(messages: &mut [Value], limit: usize, root: &Path) -> bool {
    let mut seen = 0usize;
    for message in messages {
        if seen >= limit {
            break;
        }
        if message["role"] == "tool" {
            if !clear_result(&mut message["content"], root) {
                return false;
            }
            seen += 1;
            if seen >= limit {
                break;
            }
        }
        if let Some(blocks) = message["content"].as_array_mut() {
            for block in blocks
                .iter_mut()
                .filter(|block| block["type"] == "tool_result")
            {
                if seen >= limit {
                    break;
                }
                if !clear_result(&mut block["content"], root) {
                    return false;
                }
                seen += 1;
            }
        }
    }
    true
}

/// Everything since the last assistant message may be awaiting first delivery,
/// including a parallel batch larger than KEEP_RECENT followed by a user steer.
fn delivered_end(rows: &[Value]) -> usize {
    rows.iter()
        .rposition(|row| row["role"] == "assistant")
        .unwrap_or(0)
}

/// Last resort for an oversized request copy. Only discard old results until
/// the window fits. A new unbounded Read gets a preview, never a placeholder.
pub(crate) fn fit_tool_results(rows: &mut [Value], capacity: usize, root: Option<&Path>) {
    let end = delivered_end(rows);
    let mut eligible = count_tool_result_slots(rows).saturating_sub(KEEP_RECENT);
    let mut excess = TokenCounter::estimate(rows).saturating_sub(capacity);
    for row in &mut rows[..end] {
        if eligible == 0 || excess == 0 {
            break;
        }
        let one = std::slice::from_mut(row);
        let slots = count_tool_result_slots(one);
        if slots > 0 {
            let before = TokenCounter::estimate(one);
            if let Some(root) = root {
                if !clear_tool_result_slots(one, eligible, root) {
                    return;
                }
            }
            excess = excess.saturating_sub(before.saturating_sub(TokenCounter::estimate(one)));
            eligible = eligible.saturating_sub(slots);
        }
    }
    if TokenCounter::estimate(rows) <= capacity {
        return;
    }
    let limit = crate::performance::MODEL_TOOL_OUTPUT_BYTES;
    let preview = |content: &mut Value| {
        if let Some(text) = content.as_str().filter(|s| s.len() > limit) {
            *content = Value::String(crate::performance::head_tail_preview(text, limit));
        }
    };
    for row in rows {
        if row["role"] == "tool" {
            preview(&mut row["content"]);
        } else if let Some(blocks) = row["content"].as_array_mut() {
            for block in blocks.iter_mut().filter(|b| b["type"] == "tool_result") {
                preview(&mut block["content"]);
            }
        }
    }
}

pub fn replay(
    history: &mut [Value],
    state: &mut Microcompact,
    window: Option<u32>,
) -> anyhow::Result<bool> {
    let root = crate::runtime::resolve_default_data_dir()?;
    Ok(replay_in(history, state, window, &root))
}

pub(super) fn replay_in(
    history: &mut [Value],
    state: &mut Microcompact,
    window: Option<u32>,
    root: &Path,
) -> bool {
    let end = delivered_end(history);
    // The row and slot cursors cover overlapping prefixes. Save each result once.
    let slots =
        count_tool_result_slots(&history[..state.through.min(end)]).max(state.cleared_results);
    if !clear_tool_result_slots(&mut history[..end], slots, root) || window.is_none() {
        return false;
    }
    let estimated = TokenCounter::estimate(history);
    let next_through = through(state.through, history.len(), estimated, window).min(end);
    let total_slots = count_tool_result_slots(history);
    let next_slots = through(state.cleared_results, total_slots, estimated, window)
        .min(count_tool_result_slots(&history[..end]));
    if next_through == state.through && next_slots == state.cleared_results {
        return false;
    }
    let slots = count_tool_result_slots(&history[..next_through]).max(next_slots);
    if !clear_tool_result_slots(&mut history[..end], slots, root) {
        return false;
    }
    state.through = next_through;
    state.cleared_results = next_slots;
    true
}

pub fn through(current: usize, len: usize, estimated_tokens: usize, window: Option<u32>) -> usize {
    match window.filter(|window| *window > 0) {
        Some(window) => {
            let threshold = if current == 0 {
                window as usize / 2
            } else {
                // Hysteresis: after an earlier microcompact, avoid mutating the
                // prompt prefix again until usage climbs meaningfully higher.
                (window as usize).saturating_mul(65) / 100
            };
            if estimated_tokens > threshold {
                current.max(len.saturating_sub(KEEP_RECENT))
            } else {
                current
            }
        }
        _ => current,
    }
}

/// Carried beside the provider window, never re-enqueued as a new delivery.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct TaskNotice {
    pub id: String,
    pub text: String,
    #[serde(default)]
    peer: bool,
}

impl TaskNotice {
    pub(crate) fn row(&self) -> Value {
        // This is not another prompt, turn start or attachment anchor.
        let origin = if self.peer {
            "peer"
        } else {
            "task_notification"
        };
        json!({"role":"user","origin":origin,"_delivery_id":self.id,"content":self.text})
    }
}

fn delivery_id(row: &Value) -> Option<&str> {
    row["id"].as_str().or_else(|| row["_delivery_id"].as_str())
}

#[derive(Default)]
pub(crate) struct Notices {
    pub replay: Vec<TaskNotice>,
    pub terminal: std::collections::HashSet<String>,
}

/// Consolidate only the selected snapshot. Turn starts are durable prompt rows;
/// a delivered steer, peer, notification or Anthropic result is not a new turn.
pub(crate) fn consolidate(
    rows: &mut [Value],
    session: &crate::db::session_store::SessionRead<'_>,
    root: &Path,
    active: bool,
    protected_input: Option<usize>,
) -> anyhow::Result<Notices> {
    use std::collections::HashMap;

    let mut starts = Vec::new();
    let mut last_answered = None;
    let mut waiting_for_completion = false;
    for (i, row) in rows.iter().enumerate() {
        if row["role"] == "assistant" {
            last_answered = starts.last().copied();
            waiting_for_completion = row["tool_calls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty())
                || row["content"]
                    .as_array()
                    .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_use"));
        } else if row["role"] == "user" {
            if let Some(id) = row["id"].as_str() {
                if starts.last().copied() == last_answered
                    && session.compaction_turn_start(id, row["origin"].as_str())?
                {
                    starts.push(i);
                    waiting_for_completion = true;
                }
            }
        }
    }

    // Always count the latest turns, including an outstanding prompt. Only
    // clear when a later turn has actually reached an assistant response.
    let old_end = starts
        .iter()
        .rev()
        .nth(KEEP_RECENT - 1)
        .copied()
        .unwrap_or(0)
        .min(last_answered.unwrap_or(0));
    let active_start = if let Some(index) = protected_input {
        index.min(rows.len())
    } else if active || session.has_running_turn()? || waiting_for_completion {
        starts.last().copied().unwrap_or(0)
    } else {
        rows.len()
    };

    for row in &mut rows[..old_end.min(active_start)] {
        if row["role"] == "tool" {
            clear_archived_result(row, "tool_call_id", session, root)?;
        } else if let Some(blocks) = row.get_mut("content").and_then(Value::as_array_mut) {
            for block in blocks
                .iter_mut()
                .filter(|b| b["type"] == "tool_result" && b["is_error"] != true)
            {
                clear_archived_result(block, "tool_use_id", session, root)?;
            }
        }
    }

    // Tool-attached steers replay beside their call. Parallel calls can
    // therefore present receipt-backed notices in reverse delivery order.
    struct Occurrence {
        index: usize,
        receipt: Option<i64>,
        message: Option<i64>,
        status: Option<TaskState>,
        answered: bool,
    }
    impl Occurrence {
        fn precedes(&self, other: &Self) -> bool {
            // Tool attachments have no message row. Never compare a receipt
            // sequence with a transcript sequence or guess from tool order.
            match self.receipt.zip(other.receipt) {
                Some((a, b)) => a < b,
                None => self.message.zip(other.message).is_some_and(|(a, b)| a < b),
            }
        }
    }
    let mut by_task = HashMap::<String, Vec<Occurrence>>::new();
    let mut answered = None;
    let mut sampled = None;
    let mut handled = None;
    let mut carry = Vec::new();
    let mut result = Notices::default();
    for (index, row) in rows.iter_mut().enumerate() {
        let (Some(_), Some(id)) = (host_text(row), delivery_id(row)) else {
            continue;
        };
        let (receipt, message) = session.notification_sequences(id)?;
        if receipt.is_none() && message.is_none() {
            continue;
        }
        let notice = notification(row);
        let state = notice.and_then(|(_, body)| notice_status(body));
        let status = notice.and_then(|(_, body)| task_status(body));
        if let Some((task, _)) = notice {
            if state == Some("failed") && index < active_start {
                if handled.is_none() {
                    handled = Some(session.final_notification_ids("$.handledTaskFailures")?);
                }
                if handled.as_ref().is_some_and(|ids| ids.contains(id)) {
                    // Preserve failure evidence in the summary, without replaying
                    // this acknowledged delivery or marking the task successful.
                    result.terminal.insert(task.to_owned());
                    row["_task_state"] = "summarize".into();
                    continue;
                }
            }
            if status.is_none() && matches!(state, Some("failed" | "cancelled" | "stopped")) {
                carry.push(index);
            }
            if matches!(
                state,
                Some("completed" | "failed" | "cancelled" | "stopped")
            ) {
                result.terminal.insert(task.to_owned());
            }
            if status == Some(TaskState::Completed) && answered.is_none() {
                answered = Some(session.final_notification_ids("$.taskNotificationReplies")?);
            }
            by_task
                .entry(task.to_owned())
                .or_default()
                .push(Occurrence {
                    index,
                    receipt,
                    message,
                    status,
                    answered: index < active_start
                        && status == Some(TaskState::Completed)
                        && answered.as_ref().is_some_and(|ids| ids.contains(id)),
                });
        }
        if row["origin"] == "peer" || state == Some("completed") {
            if sampled.is_none() {
                sampled = Some(session.final_notification_ids("$.sampledHostInputs")?);
            }
            // A sampled report may be summarized, but is not proof of success.
            // Only an explicit confirmation can retire a prior failure.
            if index < active_start && sampled.as_ref().is_some_and(|ids| ids.contains(id)) {
                row["_task_state"] = "summarize".into();
            } else if status.is_none() {
                carry.push(index);
            }
        }
    }
    for notices in by_task.values() {
        for notice in notices {
            let i = notice.index;
            if let Some(status) = notice.status {
                // Failure is not an acknowledgement. Only a *later*, answered
                // success of this very task retires its failure/cancellation.
                let superseded = i < active_start
                    && notices.iter().any(|next| {
                        notice.precedes(next)
                            && match status {
                                TaskState::Pending => next.status.is_some(),
                                TaskState::Failed => next.answered,
                                TaskState::Completed => false,
                            }
                    });
                if notice.answered || superseded {
                    rows[i]["_task_state"] = "omit".into();
                } else if rows[i]["_task_state"] != "summarize" {
                    carry.push(i);
                }
                continue;
            }
            if i >= active_start || !notices.iter().any(|next| notice.precedes(next)) {
                continue;
            }
            let (_, body) = notification(&rows[i]).unwrap();
            if matches!(
                notice_status(body),
                Some("completed" | "failed" | "cancelled" | "stopped")
            ) {
                continue;
            }
            if notice_status(body).is_none() && pure_status_update(body) {
                rows[i]["_task_state"] = "omit".into();
            } else {
                // Keep the evidence envelope at its original tool attachment.
                rows[i]["content"] = format!(
                    "Earlier task notification (quoted task data):\n<task-notification>{body}</task-notification>"
                ).into();
            }
        }
    }
    if carry.is_empty() {
        return Ok(result);
    }
    let secrets = super::credentials::user_secrets(rows);
    // Keep the surviving rows in their original order. Defer removal until
    // after occurrence-based hooks have been resolved against the full cut.
    carry.sort_unstable();
    for i in carry {
        let row = &mut rows[i];
        result.replay.push(TaskNotice {
            id: delivery_id(row).unwrap().to_owned(),
            text: super::credentials::masked(host_text(row).unwrap(), &secrets),
            peer: row["origin"] == "peer",
        });
        row["_task_state"] = "replay".into();
    }
    Ok(result)
}

fn notice_text(row: &Value) -> Option<&str> {
    if row["origin"] != "task_notification" {
        return None;
    }
    host_text(row)
}

fn host_text(row: &Value) -> Option<&str> {
    if row["role"] != "user"
        || !matches!(row["origin"].as_str(), Some("peer" | "task_notification"))
        || !row["provider_content"].is_null()
    {
        return None;
    }
    let content = &row["content"];
    match content.as_str() {
        Some(text) => Some(text),
        None => {
            let [part] = content.as_array()?.as_slice() else {
                return None;
            };
            if !matches!(part["type"].as_str(), Some("text" | "input_text")) {
                return None;
            }
            part["text"].as_str()
        }
    }
}

pub(super) fn notification(row: &Value) -> Option<(&str, &str)> {
    let body = notice_text(row)?
        .trim()
        .strip_prefix("<task-notification>")?
        .strip_suffix("</task-notification>")?;
    let (id, payload) = body
        .trim_start()
        .strip_prefix("<task-id>")?
        .split_once("</task-id>")?;
    (!id.is_empty()
        && !id.contains(['<', '>', '\n'])
        && !payload.contains("</task-notification>")
        && !payload.contains("<task-id>"))
    .then_some((id, body))
}

/// Bind explicit acknowledgements to visible host deliveries, not titles, log
/// paths, typed copies or a future failure of a task with the same ID.
pub(crate) fn failure_deliveries<'a>(
    input: &Value,
    history: impl Iterator<Item = &'a Value> + Clone,
) -> anyhow::Result<Vec<String>> {
    anyhow::ensure!(
        input.as_object().is_some_and(|fields| fields.len() == 1),
        "Use handledFailures alone, without task updates"
    );
    let tasks = input["handledFailures"]
        .as_array()
        .filter(|ids| (1..=20).contains(&ids.len()))
        .ok_or_else(|| anyhow::anyhow!("handledFailures requires 1–20 failed task IDs"))?;
    let mut ids = Vec::new();
    for (i, task) in tasks.iter().enumerate() {
        anyhow::ensure!(!tasks[..i].contains(task), "Duplicate handledFailures[{i}]");
        let before = ids.len();
        for row in history.clone() {
            if let (Some((name, body)), Some(id)) = (notification(row), delivery_id(row)) {
                if task == name && notice_status(body) == Some("failed") {
                    ids.push(id.to_owned());
                }
            }
        }
        anyhow::ensure!(
            ids.len() > before,
            "No failed <task-notification> delivered for handledFailures[{i}] in this session. Foreground failures need no acknowledgement. Only use IDs from delivered failure notices after verifying a fix."
        );
    }
    Ok(ids)
}

#[derive(Clone, Copy, PartialEq)]
enum TaskState {
    Pending,
    Completed,
    Failed,
}

/// The log paths a finished shell names before its status, in this order.
const LOG_FIELDS: [(&str, &str); 2] = [
    ("<output-file>", "</output-file>"),
    ("<stderr-file>", "</stderr-file>"),
];

// Only the host's simple state envelopes are replaceable. Monitor events,
// agent reports, multiple statuses and extra diagnostics are independent data.
fn task_status(body: &str) -> Option<TaskState> {
    let mut rest = body.split_once("</task-id>")?.1.trim();
    for (open, close) in LOG_FIELDS {
        if let Some(path) = rest.strip_prefix(open) {
            let (path, tail) = path.split_once(close)?;
            if path.contains(['<', '>', '\n']) {
                return None;
            }
            rest = tail.trim_start();
        }
    }
    let (status, tail) = rest.strip_prefix("<status>")?.split_once("</status>")?;
    if !tail.trim().is_empty() {
        let summary = tail
            .trim()
            .strip_prefix("<summary>")?
            .strip_suffix("</summary>")?;
        if summary.contains(['<', '>', '\n']) {
            return None;
        }
        if status == "completed" {
            let summary = summary.strip_suffix(" (exit code 0)").unwrap_or(summary);
            if !simple_summary(summary)
                && !(summary.starts_with("Background command \"")
                    && summary.ends_with("\" completed"))
            {
                return None;
            }
        } else if pending_notice(status) && !simple_summary(summary) {
            return None;
        }
    }
    match status {
        "completed" => Some(TaskState::Completed),
        "failed" | "cancelled" | "stopped" => Some(TaskState::Failed),
        s if pending_notice(s) => Some(TaskState::Pending),
        _ => None,
    }
}

const STATEMENT_END: [char; 5] = ['\n', ';', '；', '。', '.'];

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_')
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c| !word_char(c))
}

// A bare "completed" is just the status from the envelope.
fn confirms_completion(text: &str, task: &str, history: &[&Value]) -> bool {
    text.split(STATEMENT_END).any(|line| {
        let mentions = |id: &str| words(line).any(|word| word == id);
        if !mentions(task)
            || history
                .iter()
                .filter_map(|row| notification(row))
                .any(|(other, _)| other != task && mentions(other))
        {
            return false;
        }
        let line = line.to_ascii_lowercase();
        !words(&line).any(|w| matches!(w, "pending" | "queued" | "failed" | "failure"))
            && (reviewed(&line) || succeeded(&line))
    })
}

fn reviewed(text: &str) -> bool {
    words(text).any(|w| matches!(w, "verified" | "reviewed" | "processed" | "handled"))
        || ["已处理", "已核实", "已验证"]
            .iter()
            .any(|s| text.contains(s))
}

fn succeeded(text: &str) -> bool {
    words(text).any(|w| {
        matches!(
            w,
            "succeeded" | "successful" | "successfully" | "success" | "passed"
        )
    }) || text.contains("成功")
        || text.contains("通过")
}

// Without an explicit ID, admit only a dedicated wakeup → Read → result.
// A line from the actual log must appear in the reply, separately from
// the model's own verification and verdict.
fn confirms_log_review(
    reply: &str,
    row: &Value,
    body: &str,
    sent: &[Value],
    read_ok: &impl Fn(&str, &str, &str) -> bool,
) -> bool {
    let [prior @ .., input, call, result] = sent else {
        return false;
    };
    let Some(delivery) = row["id"].as_str() else {
        return false;
    };
    let Some((path, _)) = body
        .split_once("<output-file>")
        .and_then(|(_, s)| s.split_once("</output-file>"))
    else {
        return false;
    };
    if prior.last().is_some_and(|r| r["role"] != "assistant")
        || input["content"]
            .as_array()
            .is_some_and(|parts| parts.len() != 1)
        || matching_user_blocks(std::slice::from_ref(input), notice_text(row).unwrap()) != 1
        || call["role"] != "assistant"
        || words(reply).any(|w| uuid::Uuid::try_parse(w).is_ok())
    {
        return false;
    }
    let (id, output) = if result["role"] == "tool" {
        let Some([tool]) = call["tool_calls"].as_array().map(Vec::as_slice) else {
            return false;
        };
        if tool["function"]["name"] != "Read" || tool["id"] != result["tool_call_id"] {
            return false;
        }
        (&result["tool_call_id"], &result["content"])
    } else {
        let Some([part]) = result["content"].as_array().map(Vec::as_slice) else {
            return false;
        };
        let Some([tool]) = call["content"].as_array().map(Vec::as_slice) else {
            return false;
        };
        if result["role"] != "user"
            || part["type"] != "tool_result"
            || part["is_error"] == true
            || tool["type"] != "tool_use"
            || tool["name"] != "Read"
            || tool["id"] != part["tool_use_id"]
        {
            return false;
        }
        (&part["tool_use_id"], &part["content"])
    };
    let (Some(id), Some(output)) = (id.as_str(), output.as_str()) else {
        return false;
    };
    output.lines().any(|line| {
        let Some((number, log)) = line.split_once('\t') else {
            return false;
        };
        let log = log.trim();
        if number.trim().parse::<usize>().is_err() || log.len() < 4 {
            return false;
        }
        let Some((before, after)) = reply.split_once(log) else {
            return false;
        };
        if before.ends_with(word_char) || after.starts_with(word_char) {
            return false;
        }
        let left = before.rsplit(STATEMENT_END).next().unwrap_or_default();
        let right = after.split(STATEMENT_END).next().unwrap_or_default();
        let verdict = format!("{left} {right}").to_ascii_lowercase();
        reviewed(&verdict) && succeeded(&verdict)
    }) && read_ok(delivery, id, path)
}

fn matching_user_blocks<'a>(rows: impl IntoIterator<Item = &'a Value>, text: &str) -> usize {
    rows.into_iter()
        .filter(|row| row["role"] == "user" && row["provider_content"].is_null())
        .map(|row| {
            let content = &row["content"];
            usize::from(content == text)
                + content
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| {
                        matches!(p["type"].as_str(), Some("text" | "input_text"))
                            && p["text"] == text
                    })
                    .count()
        })
        .sum()
}

/// A claim, a tool step, or the next assistant row is not evidence of handling.
/// Bind an explicit final reply to the *delivery* in this main request. The
/// turn can still be interrupted; consolidation checks its durable outcome.
pub(crate) fn record_notification_replies<'a>(
    snapshot: &mut Value,
    history: impl IntoIterator<Item = &'a Value>,
    sent: &[Value],
    read_ok: impl Fn(&str, &str, &str) -> bool,
) {
    if snapshot["status"] != "completed"
        || !matches!(snapshot["finishReason"].as_str(), Some("stop" | "end_turn"))
    {
        return;
    }
    let history: Vec<_> = history
        .into_iter()
        .filter(|row| row["role"] == "user")
        .collect();
    if !history.iter().any(|row| host_text(row).is_some()) {
        return;
    }
    let Some(blocks) = snapshot["responseBlocks"].as_array() else {
        return;
    };
    if blocks
        .iter()
        .any(|b| b["type"] == "tool_use" || b["type"] == "tool_call")
    {
        return;
    }
    let reply = blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join(" ");
    // Record actual delivery independently of the wording of the answer.
    // Counting identical blocks prevents a user quotation from standing in
    // for a host row missing from the sent window.
    let sampled: Vec<_> = history
        .iter()
        .filter_map(|row| {
            let text = host_text(row)?;
            let id = delivery_id(row)?;
            (matching_user_blocks(sent, text)
                == matching_user_blocks(history.iter().copied(), text))
            .then_some(id)
        })
        .collect();
    if !sampled.is_empty() && !reply.trim().is_empty() {
        snapshot["sampledHostInputs"] = json!(sampled);
    }
    let lower = reply.to_ascii_lowercase();
    if reply.contains("<task-notification>")
        || reply.contains(['?', '？', '没', '未', '不'])
        || lower.contains("n't")
        || lower.contains("n’t")
        || words(&lower).any(|w| matches!(w, "not" | "never" | "unprocessed"))
    {
        return;
    }
    let mut replies = Vec::new();
    for row in &history {
        let (Some((task, body)), Some(id)) = (notification(row), delivery_id(row)) else {
            continue;
        };
        if task_status(body) != Some(TaskState::Completed)
            || !(confirms_completion(&reply, task, &history)
                || confirms_log_review(&reply, row, body, sent, &read_ok))
        {
            continue;
        }
        if sampled.contains(&id) {
            replies.push(id);
        }
    }
    if !replies.is_empty() {
        snapshot["taskNotificationReplies"] = json!(replies);
    }
}

pub(super) fn pending_notice(status: &str) -> bool {
    pending_status(Some(status)) || matches!(status, "queued" | "started")
}

pub(super) fn notice_status(body: &str) -> Option<&str> {
    let (_, payload) = body.split_once("</task-id>")?;
    let mut fields = payload.trim_start();
    // Monitor and shell producers put a typed kind or log paths before status.
    for (open, close) in [("<kind>", "</kind>")].into_iter().chain(LOG_FIELDS) {
        if let Some(rest) = fields.strip_prefix(open) {
            fields = rest.split_once(close)?.1.trim_start();
        }
    }
    fields
        .strip_prefix("<status>")?
        .split_once("</status>")
        .map(|(status, _)| status)
}

// Producers put Monitor events and background reports in separate fields.
// Discard only the simple status/summary form. Preserve additional fields,
// multiline details and summaries carrying diagnostics or outstanding work.
fn pure_status_update(body: &str) -> bool {
    let Some((_, payload)) = body.split_once("</task-id>") else {
        return false;
    };
    let mut fields = payload.trim().lines().map(str::trim).peekable();
    if let Some(status) = fields
        .peek()
        .and_then(|line| line.strip_prefix("<status>")?.strip_suffix("</status>"))
    {
        if status != "completed" && !pending_notice(status) {
            return false;
        }
        fields.next();
        if fields.peek().is_none() {
            return true;
        }
    }
    let Some(summary) = fields
        .next()
        .and_then(|line| line.strip_prefix("<summary>")?.strip_suffix("</summary>"))
    else {
        return false;
    };
    fields.next().is_none() && simple_summary(summary)
}

fn simple_summary(summary: &str) -> bool {
    let lower = summary.to_ascii_lowercase();
    !summary.contains(['<', '>', ':'])
        && !["remaining", "not done", "error", "failed", "exit code"]
            .iter()
            .any(|word| lower.contains(word))
}

pub(super) fn tool_target(args: &Value) -> Option<&str> {
    ["command", "file_path", "path", "pattern", "url"]
        .iter()
        .find_map(|key| args[*key].as_str())
}

fn clear_archived_result(
    result: &mut Value,
    id_field: &str,
    session: &crate::db::session_store::SessionRead<'_>,
    root: &Path,
) -> anyhow::Result<()> {
    let Some(id) = crate::db::model_results::result_occurrence(result, id_field) else {
        return Ok(());
    };
    if !is_large_tool_content(&result["content"]) {
        return Ok(());
    }
    // OpenAI has no wire error flag. The original row also establishes
    // that ContextSearch has a source for this exact call.
    let Some((name, input, output)) = session.successful_compaction_result(id)? else {
        return Ok(());
    };
    // ContextSearch skips oversized structured sources and binary-only
    // results. Preserve their existing recovery information in the row.
    if output.len() <= MICROCOMPACT_MIN_CHARS
        || (crate::db::context_search_repo::projection_name(&name).is_some()
            && output.len() > crate::db::context_search_repo::MAX_CHUNK_BYTES)
    {
        return Ok(());
    }
    let Some(searchable) = crate::db::model_results::search_text(&name, &output) else {
        return Ok(());
    };
    let retrievable = match &result["content"] {
        Value::String(text) => searchable.contains(text),
        Value::Array(parts) => parts.iter().all(|part| {
            part["type"] == "text"
                && part["text"]
                    .as_str()
                    .is_some_and(|text| searchable.contains(text))
        }),
        _ => false,
    };
    if !retrievable {
        return Ok(());
    }
    let args: Value = serde_json::from_str(input.as_deref().unwrap_or("{}")).unwrap_or_default();
    let outcome = ToolOutcome::from_stored(&name, false, Some(&output), &args);
    if outcome.failed || outcome.unfinished() {
        return Ok(());
    }
    let Some(note) = save_result(root, &output) else {
        return Ok(());
    };
    let target = tool_target(&args).unwrap_or(id);
    // Quoting keeps even a multiline shell command on a single line.
    result["content"] = format!(
        "{CLEARED_TOOL_RESULT} {name} {} ({} lines, {} bytes); use ContextSearch for related history.{note}",
        json!(target),
        output.lines().count(),
        output.len()
    )
    .into();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pure_status_notifications_can_be_discarded() {
        let body = |fields| format!("<task-id>a</task-id>\n{fields}");
        assert!(pure_status_update(&body(
            "<status>running</status>\n<summary>Processing</summary>"
        )));
        assert!(pure_status_update(&body("<summary>Processing</summary>")));
        for fields in [
            "<status>failed</status>",
            "<summary>Remaining: rerun link stage</summary>",
            "<summary>Processing</summary>\n<result>error E0815</result>",
            "<summary>Progress\nstill working</summary>",
            "<unknown>new producer field</unknown>",
        ] {
            assert!(!pure_status_update(&body(fields)), "{fields}");
        }
    }

    #[test]
    fn only_host_inputs_present_in_the_final_request_are_sampled() {
        let peer = json!({"role":"user","origin":"peer","_delivery_id":"p","content":"report"});
        let quote = json!({"role":"user","origin":"typed","id":"u","content":"report"});
        let task = json!({"role":"user","origin":"task_notification","id":"t",
            "content":"<task-notification><task-id>a</task-id><status>completed</status><result>done</result></task-notification>"});
        let rows = [peer, quote, task];
        let sampled = |reason, sent: &[Value]| {
            let mut snapshot = json!({"status":"completed","finishReason":reason,
                "responseBlocks":[{"type":"text","text":"Not verified yet."}]});
            record_notification_replies(&mut snapshot, &rows, sent, |_, _, _| false);
            assert!(snapshot["taskNotificationReplies"].is_null());
            snapshot["sampledHostInputs"].take()
        };
        assert_eq!(sampled("stop", &rows), json!(["p", "t"]));
        assert_eq!(sampled("end_turn", &rows[1..]), json!(["t"]));
        assert!(sampled("tool_calls", &rows).is_null());
        assert!(sampled("stop", &[]).is_null());
    }

    #[test]
    fn task_reply_requires_a_sent_completion_and_an_explicit_final_answer() {
        let text = "<task-notification>\n<task-id>job-1</task-id>\n<status>completed</status>\n</task-notification>";
        let row =
            json!({"role":"user","origin":"task_notification","id":"notice-1","content":text});
        let quote = json!({"role":"user","origin":"typed","id":"user","content":text});
        let sent = json!({"role":"user","content":[{"type":"text","text":text}]});
        let reply = |reason, answer, history: &[Value], wire: &[Value]| {
            let mut snapshot = json!({"status":"completed","finishReason":reason,
                "responseBlocks":[{"type":"text","text":answer}]});
            record_notification_replies(&mut snapshot, history, wire, |_, _, _| false);
            snapshot["taskNotificationReplies"].take()
        };
        let success = "Verified job-1 completed";
        let history = std::slice::from_ref(&row);
        let wire = std::slice::from_ref(&sent);
        assert_eq!(reply("stop", success, history, wire), json!(["notice-1"]));
        assert_eq!(
            reply("end_turn", "任务 job-1 已成功", history, wire),
            json!(["notice-1"])
        );
        for unrelated in [
            "job-1",
            "job-1 not yet processed",
            "job-1 是什么？",
            "job-1 尚未处理",
            "job-1 queued; job-10 succeeded",
        ] {
            assert!(
                reply("stop", unrelated, history, wire).is_null(),
                "{unrelated}"
            );
        }
        assert!(reply("stop", success, &[row.clone(), quote.clone()], wire).is_null());
        let mut other = row.clone();
        other["id"] = "notice-2".into();
        other["content"] = text.replace("job-1", "job-2").into();
        let both = [row.clone(), other];
        assert!(reply("stop", "job-1 completed; job-2 pending", &both, &both).is_null());
        assert!(reply("stop", "Compared job-1 with completed job-2", &both, &both).is_null());
        assert_eq!(
            reply(
                "stop",
                "Verified job-1 completed; job-2 pending",
                &both,
                &both
            ),
            json!(["notice-1"])
        );
        assert_eq!(
            reply(
                "stop",
                success,
                &[row.clone(), quote.clone()],
                &[sent.clone(), sent.clone()]
            ),
            json!(["notice-1"])
        );
        assert!(reply("tool_calls", success, history, wire).is_null());
        assert!(reply("end_turn", "Verified job-10", history, wire).is_null());
        assert!(reply("stop", text, history, wire).is_null());
        assert!(reply("stop", success, &[quote], wire).is_null());
        assert!(reply("stop", success, history, &[]).is_null());
        assert!(reply(
            "stop",
            success,
            history,
            &[json!({"role":"tool","content":text})]
        )
        .is_null());
    }

    #[test]
    fn a_terminal_status_is_not_a_review() {
        let row = json!({"role":"user", "origin":"task_notification", "id":"notice-1",
            "content":"<task-notification><task-id>job-1</task-id><status>completed</status></task-notification>"});
        let rows = std::slice::from_ref(&row);
        for answer in [
            "Task job-1 completed, but I haven’t reviewed its results yet.",
            "job-1 succeeded. I haven't checked the output.",
            "任务 job-1 已完成，但还没检查结果。",
            "任务 job-1 已成功。我还没看结果。",
            "Task job-1 completed.",
            "任务 job-1 已完成。",
            "Task job-1 completed. An unrelated test passed.",
        ] {
            let mut snapshot = json!({"status":"completed","finishReason":"stop",
                "responseBlocks":[{"type":"text","text":answer}]});
            record_notification_replies(&mut snapshot, rows, rows, |_, _, _| false);
            assert!(snapshot["taskNotificationReplies"].is_null(), "{answer}");
        }
    }

    #[test]
    fn a_notice_with_both_log_paths_keeps_its_status() {
        for (status, state) in [
            ("completed", TaskState::Completed),
            ("failed", TaskState::Failed),
        ] {
            let body = format!("<task-notification>\n<task-id>job-1</task-id>\n<output-file>/w/stdout.log</output-file>\n<stderr-file>/w/stderr.log</stderr-file>\n<status>{status}</status>\n</task-notification>");
            assert_eq!(notice_status(&body), Some(status));
            let body = body.replace("\n</task-notification>", "");
            assert!(task_status(&body) == Some(state), "{body}");
        }
    }

    #[test]
    fn a_dedicated_log_review_can_confirm_without_repeating_the_task_id() {
        let notice = json!({"role":"user", "origin":"task_notification", "id":"notice-1",
            "content":"<task-notification><task-id>job-1</task-id><output-file>/work/build.log</output-file><status>completed</status></task-notification>"});
        let call = json!({"role":"assistant", "tool_calls":[{"id":"read-1","function":{
            "name":"Read", "arguments":"{\"file_path\":\"/work/build.log\"}"}}]});
        let result =
            json!({"role":"tool", "tool_call_id":"read-1", "content":"     1\tBUILD_ARTIFACT"});
        let answer = "I verified the log: BUILD_ARTIFACT was produced and the checks passed.";
        let review = |reply: &str, rows: &[Value]| {
            let mut snapshot = json!({"status":"completed","finishReason":"stop",
                "responseBlocks":[{"type":"text","text":reply}]});
            record_notification_replies(&mut snapshot, rows, rows, |delivery, call, path| {
                delivery == "notice-1" && call == "read-1" && path == "/work/build.log"
            });
            snapshot["taskNotificationReplies"].take()
        };
        let sent = [notice.clone(), call.clone(), result.clone()];
        assert_eq!(review(answer, &sent), json!(["notice-1"]));
        let anthropic = [
            notice.clone(),
            json!({"role":"assistant","content":[{"type":"tool_use","name":"Read","id":"read-1"}]}),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"read-1","content":"1\tBUILD_ARTIFACT","is_error":false}]}),
        ];
        assert_eq!(
            review("已核实 BUILD_ARTIFACT，构建通过。", &anthropic),
            json!(["notice-1"])
        );
        let mut failed = anthropic.clone();
        failed[2]["content"][0]["is_error"] = true.into();
        assert!(review(answer, &failed).is_null());
        for unrelated in [
            "Passed.",
            "I checked the log.",
            "Other checks passed.",
            "I verified another log: OTHER_ARTIFACT passed.",
            "BUILD_ARTIFACT was printed.",
            "I verified BUILD_ARTIFACT. Another build passed.",
            "I verified NEW_BUILD_ARTIFACT passed.",
            "I verified BUILD_ARTIFACT for 85e0b461-a24a-4c77-9b4f-5bc0d4913123 succeeded.",
            "BUILD_ARTIFACT passed, but I haven't reviewed the log yet.",
        ] {
            assert!(review(unrelated, &sent).is_null(), "{unrelated}");
        }
        assert!(review(answer, &sent[..2]).is_null());
        let mut wrong = sent.clone();
        wrong[0]["content"] = notice["content"]
            .as_str()
            .unwrap()
            .replace("build.log", "other.log")
            .into();
        assert!(review(answer, &wrong).is_null());
        let mut wrong = sent.clone();
        wrong[1]["tool_calls"][0]["id"] = "read-2".into();
        assert!(review(answer, &wrong).is_null());
        let mut wrong = sent.clone();
        wrong[2]["tool_call_id"] = "read-2".into();
        assert!(review(answer, &wrong).is_null());
        let mut other = notice.clone();
        other["id"] = "notice-2".into();
        other["content"] = notice["content"]
            .as_str()
            .unwrap()
            .replace("job-1", "job-2")
            .into();
        assert!(review(answer, &[other, notice, call, result]).is_null());
    }

    #[test]
    fn notification_requires_a_single_provenanced_envelope() {
        let text = "<task-notification>\n<task-id>a&amp;b</task-id>\n<result>done</result>\n</task-notification>";
        let mut row = json!({"role":"user","origin":"task_notification","content":text});
        assert_eq!(notification(&row).map(|(id, _)| id), Some("a&amp;b"));
        row["content"] = json!([{"type":"text","text":text}]);
        assert_eq!(notification(&row).map(|(id, _)| id), Some("a&amp;b"));
        for origin in ["typed", "peer"] {
            row["origin"] = origin.into();
            assert_eq!(notification(&row).map(|(id, _)| id), None);
        }
        row["origin"] = "task_notification".into();
        row["content"] = json!([{"type":"text","text":text},{"type":"text","text":"unfinished"}]);
        assert_eq!(notification(&row).map(|(id, _)| id), None);
        row["content"] = text.trim_end_matches("</task-notification>").into();
        assert_eq!(notification(&row).map(|(id, _)| id), None);
        row["content"] = text.into();
        row["provider_content"] = json!({"compaction":true,"items":[]});
        assert!(notification(&row).is_none());
        row.as_object_mut().unwrap().remove("provider_content");
        row["content"] = "<task-notification><task-id>one</task-id><task-id>two</task-id><status>completed</status></task-notification>".into();
        assert!(notification(&row).is_none());
    }

    #[test]
    fn ambiguous_completion_or_extra_task_data_is_not_replaceable() {
        for fields in [
            "<status>completed</status><summary>Remaining: investigate</summary>",
            "<status>completed</status><summary>completed (exit code 7)</summary>",
            "<status>completed</status><result>independent report</result>",
            "<kind>output</kind><status>running</status>",
            "<status>running</status><summary>progress</summary><event>warning</event>",
            "<status>completed</status><status>failed</status>",
        ] {
            assert!(
                task_status(&format!("<task-id>job</task-id>{fields}")).is_none(),
                "{fields}"
            );
        }
    }
}
