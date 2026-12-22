//! Only the response trace predates hooks and host substitutions. The execution
//! row supplies identity and ordering, never argument text.
use super::BLOCK;
use crate::native_engine::tool_loop::{canonical_provider_id, unqualified_tool_name};
use crate::services::compaction::credentials;
use crate::tools::context_search;
use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Called inside the writer's transaction when either half of a link arrives.
/// Repeated live snapshots must not reread completed responses or their inputs.
pub(in crate::db) fn index_request_inputs(conn: &Connection, request: &str) -> Result<()> {
    if request.is_empty()
        || !conn
            .prepare_cached(
                "SELECT 1 FROM sqlite_schema WHERE name='deepseek_code_context_search_sources'",
            )?
            .exists([])?
    {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT t.id,t.name,t.provider_call_id FROM deepseek_code_tool_calls t
         JOIN deepseek_code_model_requests r ON r.id=t.request_id AND r.message_id=t.message_id
         JOIN deepseek_code_messages m ON m.id=t.message_id AND m.conversation_id=r.conversation_id
         WHERE t.request_id=?1 AND m.role='assistant' AND t.name COLLATE NOCASE != 'ContextSearch'
           AND NOT EXISTS(SELECT 1 FROM deepseek_code_tool_call_origins WHERE tool_call_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM deepseek_code_context_search_sources WHERE kind='input' AND id=t.id)",
    )?;
    let calls = stmt.query_map([request], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    if calls.is_empty() {
        return Ok(());
    }
    let (session, raw, copied): (String, String, bool) = conn.query_row(
        "SELECT conversation_id,response_blocks_json,origin_session IS NOT NULL
         FROM deepseek_code_model_requests WHERE id=?",
        [request],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let Ok(blocks) = serde_json::from_str::<Vec<Value>>(&raw) else {
        return Ok(());
    };
    let mut used = HashSet::new();
    let mut originals = HashMap::new();
    for block in blocks {
        if !matches!(block["type"].as_str(), Some("tool_call" | "tool_use")) {
            continue;
        }
        let id = canonical_provider_id(
            block["id"].as_str().unwrap_or_default(),
            &mut used,
            originals.len(),
        );
        originals.insert(id, block);
    }
    if originals.is_empty() {
        return Ok(());
    }

    // Apply the same protection as compaction to credentials copied verbatim
    // from user text into commands without their original labels.
    let mut secrets = Vec::new();
    let mut users = conn.prepare_cached(
        "SELECT content FROM deepseek_code_messages WHERE conversation_id=? AND role='user'",
    )?;
    let mut rows = users.query([session])?;
    while let Some(row) = rows.next()? {
        secrets.extend(credentials::user_credentials(row.get_ref(0)?.as_str()?).map(str::to_owned));
    }
    secrets.sort_unstable();
    secrets.dedup();
    for (id, name, provider) in calls {
        // A branch can remap the block ID to the copied occurrence. Outside
        // that case never substitute a local ID for a mismatched provider ID.
        let block = match provider {
            Some(p) if !copied => originals.get(&p),
            Some(p) => originals.get(&id).or_else(|| originals.get(&p)),
            None => originals.get(&id),
        };
        let Some(block) = block else {
            continue;
        };
        if block["name"].as_str().map(unqualified_tool_name) != Some(&name) {
            continue;
        }
        let Some(input) = block.get("input").filter(|v| v.is_object()) else {
            continue;
        };
        let text = context_search::argument_text(&name, input, &secrets);
        if text.is_empty() {
            continue;
        }
        // Even short projections live in chunks: there is no safe inline
        // column to reopen on a cold read, and no need to reparse the request.
        conn.execute(
            "INSERT INTO deepseek_code_context_search_sources
             (kind,id,owner,sort_order,sequence,label,size,chunked,materialized)
             SELECT 'input',id,owner,sort_order,sequence,label,?2,1,1
             FROM deepseek_code_context_search_sources WHERE kind='tool' AND id=?1",
            params![id, text.len()],
        )?;
        let mut insert = conn.prepare_cached(
            "INSERT INTO deepseek_code_context_search_chunks(kind,id,part,body) VALUES ('input',?1,?2,?3)",
        )?;
        for (part, bytes) in text.as_bytes().chunks(BLOCK).enumerate() {
            insert.execute(params![id, part, bytes])?;
        }
    }
    Ok(())
}
