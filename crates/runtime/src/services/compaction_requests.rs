//! CompactContext runs between tool steps. The durable queue remains available
//! for hosts and requests saved by earlier versions.
use crate::{db::DbManager, tools::ToolDefinition};
use anyhow::{ensure, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

const KEEP_LIMIT: usize = 12_000;

/// The stored request. Overwriting the row replaces an earlier request.
#[derive(Serialize, Deserialize)]
struct Request {
    keep: String,
}

fn key(session: &str) -> String {
    format!("compaction.request.{session}")
}

fn read(conn: &Connection, session: &str) -> Result<Option<Request>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM deepseek_code_peripheral_settings WHERE key=?1",
            [key(session)],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

pub(crate) fn save(conn: &Connection, session: &str, keep: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO deepseek_code_peripheral_settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [key(session), serde_json::to_string(&Request { keep: keep.into() })?],
    )?;
    Ok(())
}

pub fn definition() -> ToolDefinition {
    ToolDefinition {
        summary: Some("Compact the conversation now and continue this turn".into()),
        name: "CompactContext".into(),
        description: "Compact the conversation immediately after this tool batch, before the next model request. This turn continues from the summary without waiting for user input. Use `keep` to specify what to preserve: the user's goal and constraints, decisions, file paths, verification results, and next steps. Refused below the configured minimum usage (default 10% of the window). Use when earlier details are no longer needed or a context-usage reminder requests it. Do not retry in a loop.".into(),
        input_schema: json!({"type":"object","properties":{"keep":{"type":"string","description":"Aim for 2000 characters or fewer; include extra detail only when necessary.","minLength":1,"maxLength":KEEP_LIMIT}},"required":["keep"],"additionalProperties":false}),
    }
}

/// Queue a request for the next compaction boundary. Refused while the context
/// is under 10% of the window, so a model cannot repeatedly summarize a nearly
/// empty conversation.
pub fn request(
    db: &impl crate::db::session_store::SessionAccess,
    session: &str,
    keep: &str,
    used_tokens: u64,
    window: u64,
) -> Result<String> {
    db.select_session(session)?.request_compaction(keep,used_tokens,window)?;
    Ok("Compaction queued. It runs before the next user message, using your `keep` text as the summary instructions. Continue or finish the current turn normally.".into())
}

pub(crate) fn validate(
    keep: &str,
    used_tokens: u64,
    window: u64,
    min_percent: u8,
) -> Result<()> {
    let length = keep.chars().count();
    ensure!(
        !keep.trim().is_empty() && length <= KEEP_LIMIT,
        "keep must contain non-blank text, 1 to {KEEP_LIMIT} characters (received {length})"
    );
    let pct = if window == 0 {
        0
    } else {
        used_tokens.saturating_mul(100) / window
    };
    ensure!(
        window > 0 && pct >= u64::from(min_percent),
        "Compaction not needed: the context is {pct}% of the window (at least {min_percent}% is required)."
    );
    Ok(())
}

/// Consume the queued request exactly once. The next turn owns it.
pub fn take(db: &DbManager, session: &str) -> Result<Option<String>> {
    db.with_conn(|conn| -> Result<Option<String>> {
        let tx = crate::db::write_transaction(conn)?;
        let request = read(&tx, session)?;
        tx.execute(
            "DELETE FROM deepseek_code_peripheral_settings WHERE key=?1",
            [key(session)],
        )?;
        tx.commit()?;
        Ok(request.map(|request| request.keep))
    })?
}

/// Drop a queued request. A successful compaction already made it obsolete.
pub fn clear(db: &DbManager, session: &str) -> Result<()> {
    db.with_conn(|conn| {
        conn.execute(
            "DELETE FROM deepseek_code_peripheral_settings WHERE key=?1",
            [key(session)],
        )
        .map(|_| ())
    })??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        runtime::{RuntimePaths, SessionStore},
        services::compaction::{commit, prepare},
    };

    fn fixture() -> (tempfile::TempDir, SessionStore, String) {
        let temp = tempfile::tempdir().unwrap();
        let paths = RuntimePaths::new(temp.path().join("data")).unwrap();
        let store = SessionStore::new(paths.open_database().unwrap());
        let id = store.create(temp.path(), "model", "provider").unwrap();
        store.append(&id, "user", "Implement task").unwrap();
        store
            .append(&id, "assistant", "Changed file, tests pending")
            .unwrap();
        (temp, store, id)
    }

    fn finish_request(store: &SessionStore, id: &str) -> Result<Option<String>> {
        let worker = store.db.open_session(id)?.delivery_owner()?;
        let Some(claim) = worker.claim_compaction()? else {
            return Ok(None);
        };
        worker.finish_compaction(
            &claim,
            &super::super::compaction::GeneratedSummary {
                input: Default::default(),
                text: "Summary".into(),
                native: None,
            },
        )?;
        Ok(Some(claim.keep))
    }

    #[test]
    fn keep_limit_counts_characters_without_truncating_the_focus() {
        let schema = definition().input_schema;
        assert_eq!(schema["properties"]["keep"]["maxLength"], 12_000);
        for n in [1, 2000, 2117, 2467, 8000, 8083, 8777, 12_000] {
            validate(&"留".repeat(n), 71, 100, 10).unwrap();
        }
        assert!(validate("  \n", 71, 100, 10).is_err());
        let error = validate(&"留".repeat(12_001), 71, 100, 10)
            .unwrap_err()
            .to_string();
        assert!(error.contains("12001") && error.contains("12000"));
    }

    #[test]
    fn a_request_below_ten_percent_is_refused() {
        let (_temp, store, id) = fixture();
        let error = request(&store.db, &id, "Keep the pending tests", 5, 100).unwrap_err();
        assert!(format!("{error:#}").contains("at least 10%"), "{error}");
        assert!(finish_request(&store, &id).unwrap().is_none());
    }

    #[test]
    fn a_request_is_saved_and_taken_once() {
        let (_temp, store, id) = fixture();
        let message = request(&store.db, &id, "Keep the pending tests", 50, 100).unwrap();
        assert!(message.starts_with("Compaction queued"), "{message}");
        assert_eq!(
            finish_request(&store, &id).unwrap().as_deref(),
            Some("Keep the pending tests")
        );
        assert!(finish_request(&store, &id).unwrap().is_none());
    }

    #[test]
    fn a_request_after_compaction_is_allowed_without_user_message_cooldown() {
        let (_temp, store, id) = fixture();
        commit(
            &store.db,
            prepare(&store.db, &id).unwrap(),
            "Task: run remaining tests",
        )
        .unwrap();
        assert!(request(&store.db, &id, "Keep the next task", 10, 100).is_ok());
        store
            .append(&id, "user", "First message after compaction")
            .unwrap();
        assert!(request(&store.db, &id, "Keep the next task", 15, 100).is_ok());
    }

    #[test]
    fn a_later_request_replaces_the_earlier_one() {
        let (_temp, store, id) = fixture();
        request(&store.db, &id, "Earlier keep text", 50, 100).unwrap();
        request(&store.db, &id, "Later keep text", 60, 100).unwrap();
        assert_eq!(
            finish_request(&store, &id).unwrap().as_deref(),
            Some("Later keep text")
        );
    }
}
