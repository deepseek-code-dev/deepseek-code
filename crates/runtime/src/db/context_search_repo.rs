//! Keyset pages over the durable transcript. Payloads are read through SQLite
//! bounded primary values or directly addressed fragments of a large value.
use super::context_search_index::{BLOCK, PROJECTED_TOOLS};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub(crate) const MAX_ROWS: usize = 25_000;
pub(crate) const MAX_CHUNK_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_SCAN_BYTES: usize = 24 * 1024 * 1024;
// A literal is at most 512 bytes. Leave space for a split UTF-8 character.
const OVERLAP_BYTES: usize = 516;

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Range {
    #[default]
    All,
    Before,
    After,
}

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct Key {
    order: i64,
    sequence: i64,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Position {
    message: Key,
    part: Part,
}

#[derive(Clone, Deserialize, Serialize)]
enum Part {
    Start,
    Tool {
        key: Key,
        part: ToolPart,
        offset: usize,
    },
    Text {
        offset: usize,
    },
    Paste {
        index: usize,
        offset: usize,
    },
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum ToolPart {
    Output,
    Input,
}

#[derive(Clone, Serialize)]
pub(crate) struct Location {
    pub message_id: String,
    pub turn_id: Option<String>,
    pub timestamp: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    part: Option<ToolPart>,
}

pub(crate) struct Source {
    pub position: Position,
    pub location: Location,
    pub text: String,
    pub recovery: Option<crate::native_engine::tool_loop::Recovery>,
    pub overlap: usize,
    pub invalid_utf8: bool,
    pub preceded: bool,
    pub truncated: bool,
}

pub(crate) struct Transcript {
    pub boundary_id: Option<String>,
    pub sources: Vec<Source>,
    pub next: Option<Position>,
    pub skipped_structured_sources: usize,
    #[cfg(test)]
    pub bytes_read: usize,
}

#[derive(Clone, Copy)]
pub(crate) enum Boundary<'a> {
    Latest,
    Pinned(Option<&'a str>),
}

pub(crate) struct Selection<'a> {
    pub range: Range,
    pub boundary: Boundary<'a>,
    pub role: Option<&'a str>,
    pub tool_name: Option<&'a str>,
    pub position: Option<&'a Position>,
}

pub(crate) fn projection_name(name: &str) -> Option<&'static str> {
    PROJECTED_TOOLS
        .into_iter()
        .find(|tool| tool.eq_ignore_ascii_case(name))
}

fn find_boundary(
    conn: &Connection,
    session: &str,
    boundary: Boundary<'_>,
) -> Result<Option<(Key, String)>> {
    let read = |row: &rusqlite::Row<'_>| {
        Ok((
            Key {
                order: row.get(0)?,
                sequence: row.get(1)?,
            },
            row.get(2)?,
        ))
    };
    match boundary {
        Boundary::Latest => Ok(conn
            .query_row(
                "SELECT sort_order,sequence,id FROM deepseek_code_context_search_sources INDEXED BY context_search_boundary_order
             WHERE owner=?1 AND kind='message' AND boundary=1
             ORDER BY sort_order DESC,sequence DESC LIMIT 1",
                [session],
                read,
            )
            .optional()?),
        Boundary::Pinned(None) => Ok(None),
        Boundary::Pinned(Some(id)) => {
            let boundary = conn
                .query_row(
                    "SELECT sort_order,sequence,id FROM deepseek_code_context_search_sources
                 WHERE id=?2 AND owner=?1 AND kind='message' AND boundary=1",
                    params![session, id],
                    read,
                )
                .optional()?;
            ensure!(
                boundary.is_some(),
                "Unknown compaction boundary in this session"
            );
            Ok(boundary)
        }
    }
}

pub(crate) fn read(
    conn: &Connection,
    session: &str,
    selection: Selection<'_>,
    root: &Path,
) -> Result<Transcript> {
    let tx = conn.unchecked_transaction()?;
    let result = read_snapshot(&tx, session, selection, root)?;
    tx.commit()?;
    Ok(result)
}

pub(crate) fn read_snapshot(
    tx: &Connection,
    session: &str,
    selection: Selection<'_>,
    root: &Path,
) -> Result<Transcript> {
    let mut page = Page::new(tx, root)?;
    let boundary = find_boundary(tx, session, selection.boundary)?;
    page.transcript.boundary_id = boundary.as_ref().map(|(_, id)| id.clone());
    if selection.range != Range::Before || boundary.is_some() {
        read_page(
            tx,
            session,
            &selection,
            boundary.as_ref().map(|(key, _)| key),
            &mut page,
        )?;
    }
    #[cfg(test)]
    {
        page.transcript.bytes_read = page.payload_read;
    }
    Ok(page.transcript)
}

fn read_page(
    conn: &Connection,
    session: &str,
    selection: &Selection<'_>,
    boundary: Option<&Key>,
    page: &mut Page<'_>,
) -> Result<()> {
    let initial = selection.position;
    let lower = boundary.filter(|_| selection.range == Range::After);
    let before = boundary.filter(|_| selection.range == Range::Before);
    let upper = match (initial.map(|position| &position.message), before) {
        (Some(anchor), Some(before)) if anchor < before => Some((anchor, "<=")),
        (_, Some(before)) => Some((before, "<")),
        (Some(anchor), None) => Some((anchor, "<=")),
        (None, None) => None,
    };
    // Both keys are explicit index columns, so pages also seek directly among
    // rows with the same sort order, which can occur in imported transcripts.
    let upper_clause = upper.map_or(String::new(), |(_, op)| {
        format!("AND (sort_order,sequence){op}(?2,?3)")
    });
    let lower_clause = if lower.is_some() {
        "AND (sort_order,sequence)>(?4,?5)"
    } else {
        ""
    };
    let mut messages = conn.prepare(&format!(
        "SELECT sort_order,sequence,id,label,stamp,boundary,size,chunked,materialized,recovery
         FROM deepseek_code_context_search_sources INDEXED BY context_search_order WHERE kind='message' AND owner=?1 {upper_clause} {lower_clause}
         ORDER BY sort_order DESC,sequence DESC LIMIT ?6"
    ))?;
    let mut rows = messages.query(params![
        session,
        upper.map(|(key, _)| key.order),
        upper.map(|(key, _)| key.sequence),
        lower.map(|key| key.order),
        lower.map(|key| key.sequence),
        MAX_ROWS + 1,
    ])?;
    let tools_available = selection.role.is_none_or(|role| role == "tool");
    const TOOL_ROWS: &str = "SELECT sort_order,sequence,id,label,size,chunked,
                    EXISTS(SELECT 1 FROM deepseek_code_tool_call_origins o WHERE o.tool_call_id=s.id),materialized,recovery,
                    (SELECT i.size FROM deepseek_code_context_search_sources i WHERE i.kind='input' AND i.id=s.id)
             FROM deepseek_code_context_search_sources s INDEXED BY context_search_order WHERE kind='tool' AND owner=?1";
    const TOOL_ORDER: &str = "ORDER BY sort_order DESC,sequence DESC LIMIT ?4";
    let mut tools = if tools_available {
        Some(conn.prepare_cached(&format!("{TOOL_ROWS} {TOOL_ORDER}"))?)
    } else {
        None
    };
    let mut resumed_tools = tools_available
        .then(|| {
            conn.prepare_cached(&format!(
                "{TOOL_ROWS} AND (sort_order,sequence)<=(?2,?3) {TOOL_ORDER}"
            ))
        })
        .transpose()?;
    let mut turn = conn.prepare_cached(
        "SELECT tr.id FROM deepseek_code_message_turns mt
         JOIN deepseek_code_execution_turns tr ON tr.id=mt.turn_id AND tr.conversation_id=?2
         WHERE mt.message_id=?1",
    )?;
    while let Some(row) = rows.next()? {
        let message = Key {
            order: row.get(0)?,
            sequence: row.get(1)?,
        };
        let start = initial
            .filter(|p| p.message == message)
            .map_or(&Part::Start, |p| &p.part);
        if !page.visit_row(conn, || Position {
            message: message.clone(),
            part: start.clone(),
        }) {
            break;
        }
        if row.get::<_, Option<bool>>(5)?.unwrap_or(false) {
            continue;
        }
        let id: String = row.get(2)?;
        let role: String = row.get(3)?;
        let timestamp: String = row.get(4)?;
        let mut location = |tool: Option<(&str, &str, ToolPart)>| -> Result<Location> {
            let turn_id = turn
                .query_row(params![id, session], |row| row.get(0))
                .optional()?;
            Ok(Location {
                message_id: id.clone(),
                turn_id,
                timestamp: timestamp.clone(),
                role: if tool.is_some() {
                    "tool".into()
                } else {
                    role.clone()
                },
                tool_name: tool.map(|(name, _, _)| name.to_owned()),
                tool_call_id: tool.map(|(_, id, _)| id.to_owned()),
                part: tool.map(|(_, _, part)| part),
            })
        };

        let (tool_stmt, upper) = match start {
            Part::Start => (tools.as_mut(), None),
            Part::Tool { key, .. } => (resumed_tools.as_mut(), Some(key)),
            Part::Text { .. } | Part::Paste { .. } => (None, None),
        };
        if let Some(stmt) = tool_stmt {
            let mut tool_rows = stmt.query(params![
                id,
                upper.map(|key| key.order),
                upper.map(|key| key.sequence),
                page.rows_left + 1
            ])?;
            while let Some(tool) = tool_rows.next()? {
                let key = Key {
                    order: tool.get(0)?,
                    sequence: tool.get(1)?,
                };
                let (resume, offset) = match start {
                    Part::Tool { key: anchor, part, offset } if &key == anchor => (*part, *offset),
                    _ => (ToolPart::Output, 0),
                };
                let position = |part| Position {
                    message: message.clone(),
                    part: Part::Tool {
                        key: key.clone(),
                        part,
                        offset: if part == resume { offset } else { 0 },
                    },
                };
                if !page.visit_row(conn, || position(resume)) {
                    return Ok(());
                }
                let name: String = tool.get(3)?;
                if name.eq_ignore_ascii_case("ContextSearch")
                    || selection
                        .tool_name
                        .is_some_and(|filter| !name.eq_ignore_ascii_case(filter))
                    || tool.get::<_, bool>(6)?
                {
                    continue;
                }
                // Newest first within a call too. A cursor on the input must
                // not replay its output, even when both contain the query.
                let call: String = tool.get(2)?;
                if resume == ToolPart::Output {
                    let size: i64 = tool.get(4)?;
                    if size == -2 {
                        page.transcript.skipped_structured_sources += 1;
                    } else if size >= 0 && !page.read_source(
                        conn, session, size as usize, tool.get(5)?, tool.get(7)?, tool.get(8)?,
                        position(ToolPart::Output), location(Some((&name, &call, ToolPart::Output)))?,
                    )? {
                        return Ok(());
                    }
                }
                if let Some(size) = tool.get::<_, Option<usize>>(9)? {
                    if (resume != ToolPart::Input
                        && !page.visit_row(conn, || position(ToolPart::Input)))
                        || !page.read_source(
                            conn, session, size, true, 1, None,
                            position(ToolPart::Input), location(Some((&name, &call, ToolPart::Input)))?,
                        )? {
                        return Ok(());
                    }
                }
            }
        }
        if selection.tool_name.is_none()
            && matches!(role.as_str(), "user" | "assistant")
            && selection.role.is_none_or(|filter| filter == role)
        {
            let location = location(None)?;
            let position = Position {
                message,
                part: match start {
                    Part::Text { .. } | Part::Paste { .. } => start.clone(),
                    _ => Part::Text { offset: 0 },
                },
            };
            if !page.read_source(
                conn,
                session,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
                position,
                location,
            )? {
                break;
            }
        }
    }
    Ok(())
}

struct Page<'a> {
    root: &'a Path,
    rows_left: usize,
    payload_read: usize,
    initial_misses: u32,
    page_size: usize,
    transcript: Transcript,
}

impl<'a> Page<'a> {
    fn new(conn: &Connection, root: &'a Path) -> Result<Self> {
        Ok(Self {
            root,
            rows_left: MAX_ROWS,
            payload_read: 0,
            initial_misses: cache_misses(conn),
            page_size: conn.query_row("PRAGMA page_size", [], |r| r.get(0))?,
            transcript: Transcript {
                boundary_id: None,
                sources: Vec::new(),
                next: None,
                skipped_structured_sources: 0,
                #[cfg(test)]
                bytes_read: 0,
            },
        })
    }

    // SQLite can read overflow bytes directly or through its pager. Charge
    // requested bytes and pager misses conservatively, including metadata and
    // index pages. Reserve space for a B-tree seek and partial end fragments.
    fn available(&self, conn: &Connection) -> usize {
        let misses = cache_misses(conn).wrapping_sub(self.initial_misses) as usize;
        let spent = misses
            .saturating_mul(self.page_size)
            .saturating_add(self.payload_read);
        MAX_SCAN_BYTES
            .saturating_sub(spent)
            .saturating_sub(32 * self.page_size + 2 * BLOCK)
            / 2
    }

    fn visit_row(&mut self, conn: &Connection, position: impl FnOnce() -> Position) -> bool {
        if self.rows_left == 0 || self.available(conn) == 0 {
            self.transcript.next = Some(position());
            return false;
        }
        self.rows_left -= 1;
        true
    }

    fn read_source(
        &mut self,
        conn: &Connection,
        session: &str,
        len: usize,
        chunked: bool,
        materialization: i64,
        recovery: Option<String>,
        position: Position,
        location: Location,
    ) -> Result<bool> {
        let (kind, offset) = match position.part {
            Part::Tool { part: ToolPart::Input, offset, .. } => ("input", offset),
            Part::Tool { part: ToolPart::Output, offset, .. } => ("tool", offset),
            Part::Text { offset } => ("message", offset),
            Part::Paste { .. } => ("message", 0),
            Part::Start => unreachable!("source has a selected part"),
        };
        let available = self.available(conn);
        let id = location
            .tool_call_id
            .as_deref()
            .unwrap_or(&location.message_id);
        let mut recovery = recovery.map(|v| serde_json::from_str(&v)).transpose()?;
        let materialized = materialization == 1;
        let legacy = if materialization != 0 {
            None
        } else if let Some(name) = location
            .tool_name
            .as_deref()
            .filter(|name| crate::native_engine::tool_loop::eligible(name))
        {
            super::model_results::legacy_search(conn, session, name, id, false)?
        } else if location.role == "user"
            && len >= crate::tools::background_shell::NOTIFICATION_START.len()
        {
            let size = crate::tools::background_shell::NOTIFICATION_START.len();
            let (prefix, charged) =
                super::context_search_index::read_bytes(conn, kind, id, chunked, false, 0, size)?;
            self.payload_read += charged;
            if prefix == crate::tools::background_shell::NOTIFICATION_START.as_bytes() {
                super::model_results::legacy_search(conn, session, "Monitor", id, true)?
            } else {
                None
            }
        } else {
            None
        };
        let legacy = legacy.map(|view| {
            recovery = Some(view.recovery);
            view.text
        });
        let len = legacy.as_ref().map_or(len, String::len);
        let structured = !materialized
            && legacy.is_none()
            && location
                .tool_name
                .as_deref()
                .and_then(projection_name)
                .is_some();
        ensure!(
            !structured || offset == 0,
            "Invalid structured result cursor"
        );
        if structured && len > MAX_CHUNK_BYTES {
            self.transcript.skipped_structured_sources += 1;
            return Ok(true);
        }
        if offset > 0 && offset >= len {
            // The source may have been replaced between pages.
            return Ok(true);
        }
        let start = offset.saturating_sub(OVERLAP_BYTES);
        let count = (len - start).min(MAX_CHUNK_BYTES).min(available);
        let truncated = start + count < len;
        // Never interpret a partial message or a model projection as a paste
        // reference. Keep the marker and surrounding instructions together.
        let check_pastes = location.role == "user"
            && offset == 0
            && len <= MAX_CHUNK_BYTES
            && !materialized
            && legacy.is_none();
        if truncated && (structured || check_pastes || count <= offset - start + 4) {
            self.transcript.next = Some(position);
            return Ok(false);
        }
        let (bytes, charged) = if let Some(text) = &legacy {
            (text.as_bytes()[start..start + count].to_vec(), count)
        } else {
            super::context_search_index::read_bytes(
                conn,
                kind,
                id,
                chunked,
                materialized,
                start,
                count,
            )?
        };
        self.payload_read += charged;
        let paths = if check_pastes {
            std::str::from_utf8(&bytes)
                .map(|message| crate::large_paste::references(self.root, message))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let (first, resume) = match position.part {
            Part::Paste { index, offset } => (index, offset),
            _ if paths.is_empty() => {
                return self.push_chunk(
                    position, location, recovery, &bytes, offset, truncated, structured,
                );
            }
            _ => {
                self.push_chunk(
                    position.clone(),
                    location.clone(),
                    recovery,
                    &bytes,
                    offset,
                    truncated,
                    structured,
                )?;
                (0, 0)
            }
        };
        // A cursor supplies only an ordinal and offset, never a filesystem path.
        // Revalidate against the saved user message on every page.
        for (index, path) in paths.into_iter().enumerate().skip(first) {
            let offset = if index == first { resume } else { 0 };
            let position = Position {
                message: position.message.clone(),
                part: Part::Paste { index, offset },
            };
            if !self.visit_row(conn, || position.clone()) {
                return Ok(false);
            }
            let Ok((mut file, len)) = open_paste(&path) else {
                continue;
            };
            if offset >= len {
                continue;
            }
            let start = offset.saturating_sub(OVERLAP_BYTES);
            let count = (len - start).min(MAX_CHUNK_BYTES).min(self.available(conn));
            let truncated = start + count < len;
            if truncated && count <= offset - start + 4 {
                self.transcript.next = Some(position);
                return Ok(false);
            }
            self.payload_read += count;
            let mut bytes = vec![0; count];
            if file.seek(SeekFrom::Start(start as u64)).is_err()
                || file.read_exact(&mut bytes).is_err()
            {
                continue;
            }
            let recovery = crate::native_engine::tool_loop::Recovery {
                path: path.to_string_lossy().into_owned(),
                spans: Vec::new(),
            };
            if !self.push_chunk(
                position,
                location.clone(),
                Some(recovery),
                &bytes,
                offset,
                truncated,
                false,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn push_chunk(
        &mut self,
        position: Position,
        location: Location,
        mut recovery: Option<crate::native_engine::tool_loop::Recovery>,
        bytes: &[u8],
        offset: usize,
        truncated: bool,
        structured: bool,
    ) -> Result<bool> {
        let start = offset.saturating_sub(OVERLAP_BYTES);
        let count = bytes.len();
        let mut head = 0;
        if start > 0 {
            while head < (offset - start).min(3) && bytes[head] & 0xc0 == 0x80 {
                head += 1;
            }
        }
        let mut end = count;
        if truncated {
            if let Some(chunk) = bytes[head..].utf8_chunks().last() {
                let invalid = chunk.invalid();
                if std::str::from_utf8(invalid).is_err_and(|error| error.error_len().is_none()) {
                    end -= invalid.len();
                }
            }
        }
        let overlap = String::from_utf8_lossy(&bytes[head..offset - start]).len();
        let text = String::from_utf8_lossy(&bytes[head..end]);
        let invalid_utf8 = matches!(text, std::borrow::Cow::Owned(_));
        if truncated {
            let offset = start + end;
            let part = match &position.part {
                Part::Tool { key, part, .. } => Part::Tool {
                    key: key.clone(),
                    part: *part,
                    offset,
                },
                Part::Text { .. } => Part::Text { offset },
                Part::Paste { index, .. } => Part::Paste {
                    index: *index,
                    offset,
                },
                Part::Start => unreachable!(),
            };
            self.transcript.next = Some(Position {
                message: position.message.clone(),
                part,
            });
        }
        let text = if structured {
            let Some(text) =
                super::model_results::search_text(location.tool_name.as_deref().unwrap(), &text)
            else {
                self.transcript.skipped_structured_sources += 1;
                return Ok(true);
            };
            text.into_owned()
        } else {
            text.into_owned()
        };
        if let Some(recovery) = &mut recovery {
            let base = start + head;
            recovery.spans.retain_mut(|span| {
                if span.start < base || span.end > base + text.len() {
                    return false;
                }
                *span = span.start - base..span.end - base;
                true
            });
        }
        self.transcript.sources.push(Source {
            position,
            location,
            text,
            recovery,
            overlap,
            invalid_utf8,
            preceded: start + head > 0,
            truncated,
        });
        Ok(!truncated)
    }
}

fn open_paste(path: &Path) -> std::io::Result<(std::fs::File, usize)> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok((file, usize::try_from(meta.len()).unwrap_or(usize::MAX)))
}

/// Each scan has exclusive use of its pooled connection. The SQLite handle
/// lives at least as long as the reference and both output pointers are valid.
fn cache_misses(conn: &Connection) -> u32 {
    let mut misses = 0;
    let mut highwater = 0;
    unsafe {
        rusqlite::ffi::sqlite3_db_status(
            conn.handle(),
            rusqlite::ffi::SQLITE_DBSTATUS_CACHE_MISS,
            &mut misses,
            &mut highwater,
            0,
        );
    }
    misses as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{context_search_index, schema::SCHEMA_SQL};

    #[test]
    fn context_search_cold_reads_skip_large_rows_and_seek_directly_to_a_deep_cursor() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("legacy.db");
        let mut writer = Connection::open(&path).unwrap();
        let source: String = writer
            .query_row("SELECT sqlite_source_id()", [], |r| r.get(0))
            .unwrap();
        eprintln!("SQLite {} {source}", rusqlite::version());
        writer.execute_batch(SCHEMA_SQL).unwrap();
        writer
            .execute_batch(
                "INSERT INTO deepseek_code_conversations(id,created_at,updated_at) VALUES('s','now','now')",
            )
            .unwrap();
        for n in 0..4 {
            writer
                .execute(
                    "INSERT INTO deepseek_code_messages(id,conversation_id,role,content,created_at,sort_order)
                VALUES(?1,'s','assistant',CAST(zeroblob(?2) AS TEXT),'now',?3)",
                    params![format!("old-{n}"), 32 * 1024 * 1024, n],
                )
                .unwrap();
        }
        let marker = "deep-visible-marker";
        let deep = 4 * MAX_CHUNK_BYTES - 3 * OVERLAP_BYTES;
        let value = "x".repeat(deep) + marker;
        writer
            .execute(
                "INSERT INTO deepseek_code_tool_calls(id,message_id,name,input,output,sort_order)
            VALUES('large','old-3','FixtureTool',zeroblob(2000000),?1,0)",
                [&value],
            )
            .unwrap();
        let tx = writer.transaction().unwrap();
        context_search_index::migrate(&tx).unwrap();
        tx.commit().unwrap();

        let cold_page = |role, position: Option<&Position>| {
            let db = Connection::open(&path).unwrap();
            db.execute_batch("PRAGMA mmap_size=0; PRAGMA cache_size=-256;")
                .unwrap();
            let page_size: usize = db.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap();
            let misses = cache_misses(&db);
            #[cfg(target_os = "linux")]
            let before = thread_read_bytes();
            let result = read(
                &db,
                "s",
                Selection {
                    range: Range::All,
                    boundary: Boundary::Latest,
                    role: Some(role),
                    tool_name: None,
                    position,
                },
                temp.path(),
            )
            .unwrap();
            let page_bytes = (cache_misses(&db) - misses) as usize * page_size;
            // Direct overflow reads can bypass the pager. On Linux also measure
            // bytes returned by read/pread on this test thread, with mmap off.
            #[cfg(target_os = "linux")]
            let observed = thread_read_bytes() - before;
            #[cfg(not(target_os = "linux"))]
            let observed = page_bytes;
            eprintln!("cold {role} query: {observed} read bytes, {page_bytes} pager-miss bytes");
            assert!(observed <= MAX_SCAN_BYTES, "{observed}");
            (result, observed)
        };
        let (skipped, skipped_bytes) = cold_page("user", None);
        assert!(skipped.sources.is_empty() && skipped.next.is_none());
        assert!(skipped_bytes < 256 * 1024, "{skipped_bytes}");
        writer
            .execute(
                "INSERT INTO deepseek_code_messages(id,conversation_id,role,content,created_at,sort_order)
            VALUES('new','s','user',?1,'now',5)",
                [&value],
            )
            .unwrap();
        for role in ["tool", "user"] {
            let mut page = cold_page(role, None).0;
            for _ in 1..4 {
                page = cold_page(role, Some(&page.next.unwrap())).0;
            }
            let cursor = page.next.unwrap();
            assert!(
                matches!(cursor.part, Part::Tool { offset, .. } | Part::Text { offset } if offset == deep)
            );
            let (last, deep_bytes) = cold_page(role, Some(&cursor));
            assert!(last.next.is_none());
            assert!(last.sources[0].text.ends_with(marker));
            assert!(deep_bytes < 256 * 1024, "{deep_bytes}");
        }

        // Try to read 24 MiB of eligible data plus its metadata on one page.
        // Follow every cursor and account for the intentional overlap exactly once.
        let payload = "p".repeat(MAX_SCAN_BYTES / 4);
        writer
            .execute(
                "UPDATE deepseek_code_messages SET content=?1 WHERE role='assistant'",
                [&payload],
            )
            .unwrap();
        let mut consumed = 0;
        let mut cursor = None;
        for turn in 0..10 {
            let (page, _) = cold_page("assistant", cursor.as_ref());
            consumed += page
                .sources
                .iter()
                .map(|source| source.text.len() - source.overlap)
                .sum::<usize>();
            cursor = page.next;
            if turn == 0 {
                assert!(cursor.is_some());
            }
            if cursor.is_none() {
                break;
            }
        }
        assert!(cursor.is_none());
        assert_eq!(consumed, MAX_SCAN_BYTES);

        // Exercise incremental maintenance as well as the legacy backfill.
        writer
            .execute(
                "UPDATE deepseek_code_tool_calls SET output=?1 WHERE id='large'",
                ["replacement"],
            )
            .unwrap();
        assert_eq!(cold_page("tool", None).0.sources[0].text, "replacement");
        writer
            .execute("DELETE FROM deepseek_code_tool_calls WHERE id='large'", [])
            .unwrap();
        assert!(cold_page("tool", None).0.sources.is_empty());
        assert_eq!(
            writer
                .query_row(
                    "SELECT count(*) FROM deepseek_code_context_search_chunks WHERE kind='tool'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    }

    #[cfg(target_os = "linux")]
    fn thread_read_bytes() -> usize {
        std::fs::read_to_string("/proc/thread-self/io")
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("rchar: "))
            .unwrap()
            .parse()
            .unwrap()
    }
}
