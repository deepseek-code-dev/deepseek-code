//! A SessionSend subscription belongs to the sender incarnation, not its next
//! occupant. The queue insertion and subscription commit together in G. Only
//! the sender's normal completion collector can turn it into a notification.
use super::*;
use serde_json::json;

fn domain(sender: &SessionDb) -> String {
    format!("session-watch:{}", sender.incarnation())
}

pub(super) fn register(
    c: &Connection,
    sender: &SessionDb,
    target: &SessionDb,
    delivery: &str,
) -> Result<()> {
    ensure!(c.execute(
        "INSERT INTO deepseek_code_global_settings(domain,name,value)
         SELECT ?1,?2,?3 WHERE EXISTS(SELECT 1 FROM deepseek_code_conversations WHERE id=?4 AND incarnation=?5 AND archived=0)",
        params![domain(sender), delivery, json!([target.id(),target.incarnation()]).to_string(),sender.id(),sender.incarnation()],
    )? == 1, "Sender session changed");
    Ok(())
}

pub(super) fn bind_steer(c: &Connection, delivery: &str) -> Result<()> {
    c.execute(
        "UPDATE deepseek_code_message_metadata SET value=json_set(value,'$.sessionSendTurn',
         (SELECT id FROM deepseek_code_execution_turns WHERE status='running')) WHERE message_id=?1",
        [delivery],
    )?;
    Ok(())
}

struct Watch {
    delivery: String,
    target: String,
    incarnation: String,
    state: Option<String>,
}

impl SessionDb {
    pub(crate) fn enqueue_directive(
        &self,
        sender: &Self,
        key: &str,
        text: &str,
        mode: QueueMode,
        notify: bool,
    ) -> Result<(Admission, bool)> {
        ensure!(
            self.id() != sender.id() && self.stores.data_dir() == sender.stores.data_dir(),
            "Expected another session in this data root"
        );
        let request = format!(
            "internal-cli:session-send:{}:{}",
            sender.incarnation(),
            digest(key.as_bytes())
        );
        // Never promote model-generated instructions to typed user authority.
        self.enqueue_content(
            &request,
            &json!(text),
            mode,
            "generated",
            notify.then_some(sender),
        )
    }

    fn watched_deliveries(&self) -> Result<Vec<Watch>> {
        self.stores.global().read(|c| {
            let mut q = c.prepare_cached(
                "SELECT w.name,json_extract(w.value,'$[0]'),json_extract(w.value,'$[1]'),q.state
                 FROM deepseek_code_global_settings w
                 LEFT JOIN deepseek_code_session_input_queue q ON q.delivery_id=w.name
                 WHERE w.domain=?1",
            )?;
            let rows = q.query_map([domain(self)], |r| {
                Ok(Watch {
                    delivery: r.get(0)?,
                    target: r.get(1)?,
                    incarnation: r.get(2)?,
                    state: r.get(3)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// A one-shot sender can wait for a live recipient, not for a human to
    /// reopen a closed session. The watch itself survives either exit.
    pub fn has_active_session_watches(&self) -> Result<bool> {
        for watch in self.watched_deliveries()? {
            if watch
                .state
                .as_deref()
                .is_some_and(|state| state != "cancelled")
                && (session_messages::execution_active(self.stores.data_dir(), &watch.incarnation)?
                    || session_messages::session_open(self.stores.data_dir(), &watch.incarnation)?)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn watched_outcome(&self, watch: &Watch) -> Result<Option<(String, String)>> {
        if matches!(watch.state.as_deref(), Some("queued" | "claimed")) {
            return Ok(None);
        }
        if watch.state.as_deref() != Some("handoff")
            || !self
                .stores
                .published_incarnation_matches(&watch.target, &watch.incarnation)?
        {
            return Ok(Some(("none".into(), "cancelled".into())));
        }
        if session_messages::execution_active(self.stores.data_dir(), &watch.incarnation)? {
            return Ok(None);
        }
        let recipient = self
            .stores
            .open_recorded(&watch.target, &watch.incarnation)?;
        Ok(recipient
            .delivery_turn(&watch.delivery)?
            .filter(|turn| turn.status != "running")
            .map(|turn| (turn.turn_id.unwrap(), turn.status)))
    }

    pub(crate) fn watch_receipt(&self, id: i64, request: &str) -> Result<WatchReceipt> {
        let item = self.stores.global().read(|c| admission(c, id, self.id()))?;
        ensure!(item.request == request, "Watch delivery changed");
        if matches!(item.state.as_str(), "claimed" | "handoff") {
            if let Some(turn) = self.delivery_turn(&item.delivery)? {
                return Ok(turn);
            }
        }
        Ok(WatchReceipt {
            status: item.state,
            turn_id: None,
            started_at: None,
            ended_at: None,
            elapsed_ms: None,
        })
    }

    fn delivery_turn(&self, delivery: &str) -> Result<Option<WatchReceipt>> {
        self.read(|r| {
            // A queued turn, an in-turn message and a steer attached to a tool
            // have different receipts. Never infer ownership from latest_turn.
            Ok(r.0.query_row(
                "SELECT t.id,t.status,t.started_at,t.ended_at,t.elapsed_ms FROM deepseek_code_delivery_receipts d
                 LEFT JOIN deepseek_code_delivery_generations g ON g.delivery_id=d.delivery_id
                 LEFT JOIN deepseek_code_message_metadata m ON m.message_id=d.delivery_id
                 LEFT JOIN deepseek_code_tool_calls c ON d.kind='tool' AND c.id=d.effect_id
                 LEFT JOIN deepseek_code_message_turns mt ON mt.message_id=c.message_id
                 JOIN deepseek_code_execution_turns t ON t.id=CASE WHEN g.delivery_id IS NOT NULL THEN g.turn_id
                     WHEN d.kind='tool' THEN mt.turn_id ELSE json_extract(m.value,'$.sessionSendTurn') END
                 WHERE d.delivery_id=?1", [delivery],
                |row| Ok(WatchReceipt {
                    turn_id: Some(row.get(0)?), status: row.get(1)?, started_at: row.get(2)?,
                    ended_at: row.get(3)?, elapsed_ms: row.get(4)?,
                }),
            ).optional()?)
        })
    }

    pub(crate) fn collect_session_notices(&self) -> Result<Vec<String>> {
        let mut notices = Vec::new();
        for watch in self.watched_deliveries()? {
            let (turn, status) = match self.watched_outcome(&watch) {
                Ok(Some(outcome)) => outcome,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(%error, "Cannot inspect session delivery yet");
                    continue;
                }
            };
            let task = format!("session-{}", watch.delivery);
            let summary = format!("Session {} turn {turn} {status}", watch.target);
            let text = format!("<task-notification>\n<task-id>{task}</task-id>\n<status>{status}</status>\n<summary>{summary}</summary>\n</task-notification>");
            // This receipt is idempotent even if the sender exits before cleanup.
            if self.enqueue_worker_notice(&task, text)? {
                notices.push(format!("● {summary}"));
            }
            self.stores
                .global()
                .write("settle session watch", self.id(), false, |c| {
                    c.execute(
                        "DELETE FROM deepseek_code_global_settings WHERE domain=?1 AND name=?2",
                        params![domain(self), watch.delivery],
                    )?;
                    Ok(())
                })?;
        }
        Ok(notices)
    }
}
