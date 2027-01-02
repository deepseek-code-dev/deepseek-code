//! Telephone transcripts are passive history, never prompts for the terminal owner.
use super::{
    state, CreateOptions, GlobalSetting, ProjectSelection, SessionDb, SessionRead, SessionWrite,
    Stores,
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;
use uuid::Uuid;

impl Stores {
    /// Only the daemon supplies the line and validated (or withheld) peer.
    /// Serialize lookup, shard creation and publication, including missed calls.
    pub fn phone_session(
        &self,
        project: &Path,
        line: &str,
        peer: Option<&str>,
        model: &str,
    ) -> Result<SessionDb> {
        let create = || {
            self.create(
                &Uuid::new_v4().to_string(),
                CreateOptions {
                    title: Some(format!("Phone · {}", peer.unwrap_or("unknown"))),
                    project: Some(ProjectSelection::Workspace(project.into())),
                    workspace_mode: Some("code".into()),
                    ..CreateOptions::from_desktop_model(Some(model))?
                },
            )
        };
        let Some(number) = peer else { return create() };
        let locks = self.data_dir().join("state/locks");
        std::fs::create_dir_all(&locks)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(locks.join("phone-sessions.lock"))?;
        crate::fs::lock_file(&lock)?;
        let workspace = self.open_workspace(project)?;
        let name = format!("phone:{}", json!([workspace.id, line, number]));
        let key = GlobalSetting::ProjectConfiguration(&name);
        if let Some((id, incarnation)) = self.global().setting::<(String, String)>(key)? {
            if let Some(row) = self.conversation_metadata(&id)? {
                if !row.archived
                    && row.project_id.as_ref() == Some(&workspace.id)
                    && row.workspace_path.as_deref().map(Path::new) == Some(project)
                    && self.published_incarnation_matches(&id, &incarnation)?
                {
                    return self.open_recorded(&id, &incarnation);
                }
            }
        }
        let session = create()?;
        self.global()
            .set_setting(key, &(session.id(), session.incarnation()))?;
        Ok(session)
    }
}

#[derive(Serialize, Deserialize)]
struct Entry {
    call: String,
    role: String,
    text: String,
}

impl SessionWrite<'_> {
    pub fn append_phone(&self, call: &str, role: &str, text: &str) -> Result<()> {
        ensure!(
            matches!(role, "assistant" | "user" | "system"),
            "Invalid phone role"
        );
        let entry = Entry {
            call: call.into(),
            role: role.into(),
            text: text.into(),
        };
        // The lease owner starts and finishes its turn in this same shard.
        // Never steer it, wake it or insert speech between a tool and its result.
        if SessionRead(self.0).has_running_turn()? {
            let key = format!("phone.pending.{}", Uuid::new_v4());
            return state::set_local(self.0, &key, &serde_json::to_string(&entry)?);
        }
        self.publish_phone(entry)
    }

    fn publish_phone(&self, entry: Entry) -> Result<()> {
        let id = self.append(&entry.role, &entry.text)?;
        self.set_message_metadata(
            &id,
            &json!({"promptOrigin":"phone", "phoneCall":entry.call}),
        )
    }

    pub(super) fn flush_phone(&self) -> Result<()> {
        let mut query = self.0.prepare_cached("SELECT value FROM deepseek_code_peripheral_settings WHERE key GLOB 'phone.pending.*' ORDER BY rowid")?;
        let pending = query
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if pending.is_empty() || SessionRead(self.0).has_running_turn()? {
            return Ok(());
        }
        for raw in pending {
            self.publish_phone(serde_json::from_str(&raw)?)?;
        }
        self.0.execute(
            "DELETE FROM deepseek_code_peripheral_settings WHERE key GLOB 'phone.pending.*'",
            [],
        )?;
        Ok(())
    }
}

impl SessionRead<'_> {
    /// One snapshot includes calls queued behind a still-running terminal turn.
    /// Repeat the dated boundary so even a truncated call retains its identity.
    pub fn phone_history(&self) -> Result<String> {
        const LIMIT: usize = 16 * 1024;
        let mut recent = Vec::new();
        let mut remaining = LIMIT;
        let mut query = self.0.prepare(
            "SELECT value FROM (SELECT value, 1 AS pending, rowid AS seq FROM deepseek_code_peripheral_settings
             WHERE key GLOB 'phone.pending.*'
             UNION ALL
             SELECT json_object('call',json_extract(d.value,'$.phoneCall'),'role',m.role,'text',m.content),0,m.sort_order
             FROM deepseek_code_messages m JOIN deepseek_code_message_metadata d ON d.message_id=m.id
             WHERE json_extract(d.value,'$.promptOrigin')='phone' AND json_type(d.value,'$.phoneCall')='text'
             AND m.is_compact_boundary=0 AND m.role IN ('user','assistant','system')
             AND NOT EXISTS(SELECT 1 FROM deepseek_code_tool_calls WHERE message_id=m.id))
             ORDER BY pending DESC,seq DESC LIMIT 32")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let entry: String = row.get(0)?;
            let entry = entry.replace('<', "\\u003c").replace('>', "\\u003e");
            let Some(left) = remaining.checked_sub(entry.len() + 1) else {
                break;
            };
            remaining = left;
            recent.push(entry);
        }
        recent.reverse();
        Ok(recent.join("\n"))
    }
}
