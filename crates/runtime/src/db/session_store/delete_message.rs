use super::{layout, settings, SessionDb, SessionRead, SessionWrite};
use anyhow::{ensure, Context, Result};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OptionalExtension,
};
use std::path::PathBuf;

impl SessionDb {
    /// Remove one stored chat row, its owned calls/results and downstream
    /// summaries. Return the complete pre-edit shard, including WAL contents.
    pub fn delete_history_message(&self, message: &str) -> Result<PathBuf> {
        let _lease = self.acquire_execution()?;
        let dir = self.stores.root.layout().backups();
        std::fs::create_dir_all(&dir)?;
        let backup = tempfile::Builder::new()
            .prefix("before-delete-message-")
            .suffix(".sqlite3")
            .tempfile_in(&dir)?;
        let revision = self.read(|r| {
            ensure!(!r.has_running_turn()?, "Session has a running turn");
            ensure!(
                !message.is_empty() && r.0.prepare(
                    "SELECT 1 FROM deepseek_code_messages WHERE id=?1 AND conversation_id=?2
                     AND role IN ('user','assistant') AND NOT is_compact_boundary"
                )?.exists([message, self.id()])?,
                "Message is missing or cannot be deleted"
            );
            let mut copy = Connection::open(backup.path())?;
            ensure!(
                matches!(Backup::new(r.0, &mut copy)?.step(-1)?, StepResult::Done),
                "Could not back up session before deleting message"
            );
            layout::integrity(&copy)?;
            Ok(r.projection()?.revision)
        })?;
        backup.as_file().sync_all()?;
        let (_, path) = backup.keep()?;
        layout::sync_dir(&dir)?;

        // The execution lease excludes turns, but not every other writer.
        // Never commit an edit against anything newer than the saved snapshot.
        self.write_locked("delete history message", |w| {
            ensure!(
                SessionRead(w.0).projection()?.revision == revision,
                "Session changed during backup; reopen the message list"
            );
            w.remove_history_message(message)
        })
        .with_context(|| format!("Message deletion failed; backup: {}", path.display()))?;
        Ok(path)
    }
}

impl SessionWrite<'_> {
    fn remove_history_message(&self, message: &str) -> Result<()> {
        // Materialize the IDs before removing the anchor. A partial compaction
        // can insert a newer boundary *before* a retained input.
        let mut query = self.0.prepare(
            "SELECT id FROM deepseek_code_messages WHERE id=?1 OR
             (is_compact_boundary AND (sort_order,rowid) >
               (SELECT sort_order,rowid FROM deepseek_code_messages WHERE id=?1))",
        )?;
        let ids = query
            .query_map([message], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        self.0.execute(
            "INSERT INTO deepseek_code_compaction_cancellations
             SELECT id,'history message deleted' FROM deepseek_code_compaction_request",
            [],
        )?;
        self.0
            .execute("DELETE FROM deepseek_code_compaction_request", [])?;
        self.0
            .execute("DELETE FROM deepseek_code_compaction_checkpoint", [])?;
        self.clear_setting(settings::MICROCOMPACT)?;
        for id in ids {
            let turn: Option<String> = self
                .0
                .query_row(
                    "SELECT turn_id FROM deepseek_code_message_turns WHERE message_id=?1",
                    [&id],
                    |r| r.get(0),
                )
                .optional()?;
            self.0.execute(
                "DELETE FROM deepseek_code_peripheral_settings WHERE key IN (
                    'prompt.pending.'||?1,'memory.prompt.message.'||?1,'memory.prompt.change.'||?1,
                    'memory.prompt.summary.'||?1,'memory.prompt.index.boundary.'||?1)
                 OR (key='memory.prompt.next-input' AND value=json_quote(?1))",
                [&id],
            )?;
            // FKs cascade to native windows, typed content, requests, tool
            // occurrences (including queued inputs), attachments and metadata.
            crate::db::message_repo::delete_message(self.0, &id)?;
            if let Some(turn) = turn {
                self.0.execute(
                    "DELETE FROM deepseek_code_execution_turns WHERE id=?1 AND NOT EXISTS
                     (SELECT 1 FROM deepseek_code_message_turns WHERE turn_id=?1)",
                    [turn],
                )?;
            }
        }
        // Keep the other replies' response blocks and accounting intact.
        self.0.execute(
            "UPDATE deepseek_code_message_trajectory_requests
             SET extra_json=json_set(extra_json,'$.historyInvalidated',json('true'))
             WHERE coalesce(source,'native_engine')='native_engine'
               AND json_extract(extra_json,'$.historyInvalidated') IS NOT 1",
            [],
        )?;
        self.2.set(true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{message_repo, session_store::Stores};
    use crate::native_engine::provider_manager::ApiFormat;
    use serde_json::json;

    #[test]
    fn first_message_invalidates_summaries_and_usage_but_backup_replays_original() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let stores = Stores::open(tmp.path())?;
        let session = stores.create("edit", Default::default())?;
        let (first, cut, tail) = session.write(|w| {
            let first = w.append("user", "delete-me")?;
            w.append("assistant", "retained reply")?;
            let summary = w.append("user", "delete-me summary")?;
            w.0.execute(
                "UPDATE deepseek_code_messages SET is_compact_boundary=1 WHERE id=?1",
                [&summary],
            )?;
            let cut = w.append("user", "delete-me native")?;
            w.native_boundary(&cut, &json!([{"role":"user","content":"delete-me"}]))?;
            let tail = w.append("user", "retained prompt")?;
            let answer = w.append("assistant", "last reply")?;
            w.0.execute(
                "INSERT INTO deepseek_code_message_trajectory_requests(message_id,seq,extra_json)
                VALUES(?1,0,?2)",
                [
                    &answer,
                    &json!({"status":"completed","model":"test","inputTokens":99999}).to_string(),
                ],
            )?;
            w.0.execute(
                "INSERT INTO deepseek_code_compaction_checkpoint VALUES('cfg','req','delete-me')",
                [],
            )?;
            w.0.execute(
                "INSERT INTO deepseek_code_compaction_request VALUES(1,'pending','',?1)",
                [&answer],
            )?;
            Ok((first, cut, tail))
        })?;
        assert!(session.repository().matching_snapshot(|_| true)?.is_some());
        let backup = session.delete_history_message(&first)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(backup.metadata()?.permissions().mode() & 0o077, 0);
        }
        let copy = Connection::open_with_flags(backup, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_eq!(
            message_repo::get_message(&copy, &first)?.unwrap().content,
            "delete-me"
        );
        assert!(SessionRead(&copy)
            .native_compaction_boundary(&cut)?
            .is_some());
        let reopened = stores.open_session("edit")?;
        assert!(reopened.repository().matching_snapshot(|_| true)?.is_none());
        reopened.read(|r| {
            assert_eq!(r.projection()?.count, 3);
            assert_eq!(r.messages()?[1].id, tail);
            assert!(r.native_compaction_boundary(&cut)?.is_none());
            assert!(r.compaction_cancellation("pending")?.is_some());
            assert!(!r
                .0
                .prepare("SELECT 1 FROM deepseek_code_compaction_checkpoint")?
                .exists([])?);
            for format in [ApiFormat::OpenAI, ApiFormat::Anthropic] {
                let (history, boundary) = r.model_history(&format)?;
                let wire = serde_json::to_string(&history)?;
                assert!(boundary.is_none());
                assert!(!wire.contains("delete-me"));
                assert!(wire.contains("retained prompt"));
            }
            Ok(())
        })
    }

    #[test]
    fn last_assistant_removes_owned_tools_and_preserves_earlier_cut() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let stores = Stores::open(tmp.path())?;
        let session = stores.create("tools", Default::default())?;
        let (cut, last) = session.write(|w| {
            let cut = w.append("user", "summary")?;
            w.native_boundary(&cut, &json!([]))?;
            w.append("user", "question")?;
            let last = w.append("assistant", "remove this")?;
            message_repo::insert_tool_call(
                w.0,
                "call",
                &last,
                "Read",
                Some("{}"),
                Some("result"),
                false,
                0,
            )?;
            w.tool_note("call", "note")?;
            Ok((cut, last))
        })?;
        assert!(session.delete_history_message(&cut).is_err());
        assert!(session.delete_history_message("missing").is_err());
        let busy = session.acquire_execution()?;
        assert!(session.delete_history_message(&last).is_err());
        drop(busy);
        session.delete_history_message(&last)?;
        session.read(|r| {
            assert_eq!(r.projection()?.count, 2);
            assert_eq!(r.boundary_id()?, Some(cut));
            assert!(r.tool_note("call")?.is_none());
            assert!(!r
                .0
                .prepare("SELECT 1 FROM deepseek_code_tool_calls")?
                .exists([])?);
            Ok(())
        })
    }

    #[test]
    fn backup_failure_preserves_only_message() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let stores = Stores::open(tmp.path())?;
        let session = stores.create("single", Default::default())?;
        let id = session.write(|w| w.append("user", "must survive"))?;
        let dir = stores.root.layout().backups();
        if dir.exists() {
            std::fs::remove_dir(&dir)?;
        }
        std::fs::create_dir_all(dir.parent().unwrap())?;
        std::fs::write(&dir, "block backup")?;
        assert!(session.delete_history_message(&id).is_err());
        assert_eq!(session.read(|r| r.messages())?[0].id, id);
        std::fs::remove_file(dir)?;
        session.delete_history_message(&id)?;
        assert!(session.read(|r| r.messages())?.is_empty());
        Ok(())
    }
}
