//! Request bodies of one session (`requests.sqlite` in its record directory).
//!
//! Each request repeats almost the whole conversation. A body is therefore cut
//! between its messages, tools and other top-level fields, and each distinct
//! piece is kept once. Joining the pieces gives back the exact bytes. Because a
//! request names its own pieces, rather than changes to the one before it, a
//! compaction, a fork or another model needs no special care.
use super::{file, Result};
use anyhow::Context;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::path::Path;

const FILE: &str = "requests.sqlite";
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS deepseek_code_request_parts (
    id INTEGER PRIMARY KEY,
    hash BLOB NOT NULL UNIQUE,
    body BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_recorded_requests (
    name TEXT PRIMARY KEY,
    bytes INTEGER NOT NULL,
    parts TEXT NOT NULL
) WITHOUT ROWID;";

/// Cuts after the `[` of a top-level list, before each comma in it and before its
/// end, and before each comma between top-level fields. A comma belongs to the
/// piece after it, so a growing list leaves the earlier pieces as they were.
fn split(body: &[u8]) -> Vec<&[u8]> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut cut = |at: usize| {
        if at > start {
            pieces.push(&body[start..at]);
            start = at;
        }
    };
    let (mut depth, mut in_list) = (0usize, false);
    let (mut quoted, mut escaped) = (false, false);
    for (at, byte) in body.iter().enumerate() {
        if quoted {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'{' | b'[' => {
                depth += 1;
                if depth == 2 {
                    in_list = *byte == b'[';
                    if in_list {
                        cut(at + 1);
                    }
                }
            }
            b'}' | b']' => {
                if depth == 2 && in_list {
                    cut(at);
                }
                depth = depth.saturating_sub(1);
            }
            b',' if depth == 1 || (depth == 2 && in_list) => cut(at),
            _ => {}
        }
    }
    cut(body.len());
    pieces
}

/// `1-3,7`: new pieces get consecutive numbers, so this stays short.
fn join(ids: &[i64]) -> String {
    let mut text = String::new();
    let mut rest = ids;
    while let Some(&first) = rest.first() {
        let run = (first..).zip(rest).take_while(|(next, id)| next == *id).count();
        if !text.is_empty() {
            text.push(',');
        }
        text.push_str(&first.to_string());
        if run > 1 {
            text.push_str(&format!("-{}", first + run as i64 - 1));
        }
        rest = &rest[run..];
    }
    text
}

pub(super) fn save(dir: &Path, name: &str, body: &[u8]) -> Result<()> {
    let path = dir.join(FILE);
    // Creates it with the private mode; SQLite gives its journal the same one.
    drop(file(&path, false)?);
    let mut conn = Connection::open(&path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.execute_batch(SCHEMA)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    {
        let mut find = tx.prepare("SELECT id FROM deepseek_code_request_parts WHERE hash = ?1")?;
        let mut add =
            tx.prepare("INSERT INTO deepseek_code_request_parts(hash, body) VALUES(?1, ?2)")?;
        let mut ids = Vec::new();
        for piece in split(body) {
            let hash: [u8; 32] = Sha256::digest(piece).into();
            ids.push(match find.query_row([hash], |row| row.get(0)).optional()? {
                Some(id) => id,
                None => add.insert(params![hash, piece])?,
            });
        }
        tx.execute(
            "INSERT INTO deepseek_code_recorded_requests(name, bytes, parts) VALUES(?1, ?2, ?3)",
            params![name, body.len() as i64, join(&ids)],
        )?;
    }
    Ok(tx.commit()?)
}

fn open(dir: &Path) -> Result<Option<Connection>> {
    let path = dir.join(FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(Some(conn))
}

pub(super) fn load(dir: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    let Some(conn) = open(dir)? else {
        return Ok(None);
    };
    let found: Option<(i64, String)> = conn
        .query_row(
            "SELECT bytes, parts FROM deepseek_code_recorded_requests WHERE name = ?1",
            [name],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((bytes, parts)) = found else {
        return Ok(None);
    };
    let mut body = Vec::with_capacity(usize::try_from(bytes)?);
    let mut piece = conn.prepare("SELECT body FROM deepseek_code_request_parts WHERE id = ?1")?;
    for run in parts.split(',').filter(|run| !run.is_empty()) {
        let (first, last) = run.split_once('-').unwrap_or((run, run));
        for id in first.parse::<i64>()?..=last.parse::<i64>()? {
            piece
                .query_row([id], |row| Ok(body.extend_from_slice(row.get_ref(0)?.as_blob()?)))
                .with_context(|| format!("Part {id} of request {name} is missing"))?;
        }
    }
    anyhow::ensure!(body.len() as i64 == bytes, "Request {name} is incomplete");
    Ok(Some(body))
}

pub(super) fn size(dir: &Path, name: &str) -> Result<Option<u64>> {
    let Some(conn) = open(dir)? else {
        return Ok(None);
    };
    let bytes: Option<i64> = conn
        .query_row(
            "SELECT bytes FROM deepseek_code_recorded_requests WHERE name = ?1",
            [name],
            |row| row.get(0),
        )
        .optional()?;
    Ok(bytes.map(|bytes| bytes as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn count(dir: &Path) -> i64 {
        let conn = open(dir).unwrap().unwrap();
        conn.query_row("SELECT count(*) FROM deepseek_code_request_parts", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn pieces_follow_the_top_level_lists_and_always_join_to_the_body() {
        let body = br#"{"model":"a,b","input":[{"t":"x],[\"{"},[1,2], "s"],"o":{"l":[1,2]},"tools":[],"n":1}"#;
        let pieces: Vec<_> = split(body)
            .into_iter()
            .map(|piece| std::str::from_utf8(piece).unwrap())
            .collect();
        assert_eq!(
            pieces,
            [
                r#"{"model":"a,b""#,
                r#","input":["#,
                r#"{"t":"x],[\"{"}"#,
                ",[1,2]",
                r#", "s""#,
                "]",
                r#","o":{"l":[1,2]}"#,
                r#","tools":["#,
                "]",
                r#","n":1}"#
            ]
        );
        for body in [&b""[..], b"[1,[2,3]]", b"not json \"", b"]]}}{[,", b"\xff\x00,\\"] {
            assert_eq!(split(body).concat(), body);
        }
    }

    #[test]
    fn runs_of_numbers_are_shortened() {
        for (ids, text) in [
            (&[][..], ""),
            (&[4], "4"),
            (&[1, 2, 3, 7, 9, 8], "1-3,7,9,8"),
            (&[2, 2, 3], "2,2-3"),
        ] {
            assert_eq!(join(ids), text);
        }
    }

    #[test]
    fn a_growing_and_then_compacted_conversation_keeps_each_message_once() {
        let dir = tempfile::tempdir().unwrap();
        let tools: Vec<_> = (0..20).map(|i| json!({"name":format!("tool{i}")})).collect();
        let message = |i: usize| json!({"role":"user","content":format!("消息 {i} \"],[{{")});
        let body = |input: Vec<Value>| {
            serde_json::to_vec(&json!({"instructions":"rules","input":input,"tools":tools})).unwrap()
        };
        let mut bodies: Vec<_> = (1..40).map(|n| body((0..n).map(message).collect())).collect();
        // A compaction replaces the start and keeps the latest messages.
        let summary = json!({"role":"user","content":"summary"});
        bodies.push(body([summary].into_iter().chain((36..40).map(message)).collect()));
        for (n, body) in bodies.iter().enumerate() {
            save(dir.path(), &format!("{n}"), body).unwrap();
        }
        for (n, body) in bodies.iter().enumerate() {
            let name = format!("{n}");
            assert_eq!(load(dir.path(), &name).unwrap().as_ref(), Some(body));
            assert_eq!(size(dir.path(), &name).unwrap(), Some(body.len() as u64));
        }
        // Tools, fields and messages, plus the few pieces around the summary.
        assert!(count(dir.path()) <= 20 + 5 + 40 + 4, "{}", count(dir.path()));
        assert!(load(dir.path(), "none").unwrap().is_none());
        assert!(save(dir.path(), "0", b"{}").is_err(), "a record is never replaced");
        assert!(load(&dir.path().join("missing"), "0").unwrap().is_none());
    }
}
