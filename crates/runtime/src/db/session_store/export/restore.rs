//! Scoped recovery, not a general database importer. The checksum detects damage,
//! not authorship: even an intact archive must never authorize dispatch.
use super::super::SessionDb;
use super::*;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};

#[cfg(test)]
mod tests;

const QUEUE: &str = "app-server.queue.v1";
const GIT: &str = "app-server.git.v1";
const INPUT: &str = "app-server.input.";
const MAX_LINE: u64 = 8 * 1024 * 1024;
const MAX_SETTINGS: usize = 64 * 1024 * 1024;

// A steer delivered to a tool has a delivery ID but no standalone user row.
fn native_input(kind: &str) -> bool {
    matches!(kind, "message" | "delivery_receipt" | "delivered_inputs")
}

#[derive(Default)]
struct Backup {
    messages: Sha256,
    git: Option<Value>,
    queue: Option<Value>,
    inputs: serde_json::Map<String, Value>,
    bytes: usize,
}

impl SessionDb {
    pub fn restore_app_server(&self, archive: impl Read) -> Result<()> {
        let backup = Backup::parse(self, BufReader::new(archive))?;
        let (revision, queue) = paused_queue(backup.queue)?;
        let git = backup.git.unwrap_or_default();
        let inputs = Value::Object(backup.inputs);
        let expected = backup.messages.finalize();
        self.write(|w| {
            // Reuse the exact v1 message projection (including typed content,
            // turn links and chunks), under the same transaction as the import.
            let mut stream = Stream {
                output: std::io::sink(),
                check: &|| Ok(()),
                counts: BTreeMap::new(),
                usage: Default::default(),
                digest: Sha256::new(),
            };
            for &(kind, table, order, fields) in RECORDS {
                if native_input(kind) {
                    stream.table(w.0, kind, table, order, fields)?;
                }
            }
            ensure!(
                stream.digest.finalize() == expected,
                "Native messages do not match export"
            );
            let mut user = w.0.prepare(
                "SELECT 1 FROM deepseek_code_messages WHERE id=?1 AND role='user'
                 UNION ALL SELECT 1 FROM deepseek_code_delivery_receipts WHERE delivery_id=?1 AND kind='tool'",
            )?;
            for id in inputs.as_object().unwrap().keys() {
                ensure!(user.exists([id])?, "Unmatched App Server input");
            }
            ensure!(
                w.import_app_server(&git, revision, &queue, &inputs)?,
                "App Server state already exists or does not match"
            );
            Ok(())
        })
    }
}

impl Backup {
    fn parse(session: &SessionDb, mut reader: impl BufRead) -> Result<Self> {
        let mut backup = Self::default();
        let mut digest = Sha256::new();
        let mut counts = BTreeMap::<String, u64>::new();
        let mut line = Vec::new();
        let mut messages = None;
        loop {
            let record = read_line(&mut reader, &mut line)?;
            let kind = record["type"]
                .as_str()
                .context("Missing export record type")?;
            if counts.is_empty() {
                ensure!(
                    kind == "header"
                        && record["format"] == "deepseek-code.session"
                        && record["version"] == 1
                        && record["session_id"] == session.id
                        && record["incarnation"] == session.incarnation()
                        && record["content_revision"].is_u64()
                        && record["metadata_revision"].is_u64(),
                    "Expected a v1 export of this session incarnation"
                );
                messages = Some(
                    record["message_count"]
                        .as_u64()
                        .context("Invalid message count")?,
                );
            } else if kind == "end" {
                ensure!(
                    record["sha256"] == format!("{:x}", digest.finalize())
                        && record["counts"] == json!(counts)
                        && messages == Some(counts.get("message").copied().unwrap_or_default())
                        && reader.fill_buf()?.is_empty(),
                    "Invalid session export trailer"
                );
                break;
            } else {
                ensure!(
                    kind == "chunk" || RECORDS.iter().any(|r| r.0 == kind),
                    "Invalid export record"
                );
            }
            digest.update(&line);
            *counts.entry(kind.to_owned()).or_default() += 1;
            if native_input(kind)
                || (kind == "chunk"
                    && record["owner"]
                        .as_str()
                        .and_then(|s| s.split_once('/'))
                        .is_some_and(|(owner, _)| native_input(owner)))
            {
                backup.messages.update(&line);
            }
            if kind != "local_setting" {
                continue;
            }
            let Some(key) = record["key"].as_str() else {
                continue;
            };
            if key != GIT && key != QUEUE && !key.starts_with(INPUT) {
                continue;
            }
            let field = &record["value"];
            let raw = if let Some(text) = field.as_str() {
                text.as_bytes().to_vec()
            } else {
                let size = field["bytes"].as_u64().context("Invalid setting size")?;
                ensure!(
                    size > CHUNK as u64
                        && size <= (MAX_SETTINGS - backup.bytes) as u64
                        && field["encoding"] == "utf8"
                        && field["owner"]
                            .as_str()
                            .is_some_and(|s| s.starts_with("local_setting/"))
                        && field["chunks"] == size.div_ceil(CHUNK as u64),
                    "Invalid App Server setting descriptor"
                );
                let mut bytes = Vec::new();
                for index in 0..size.div_ceil(CHUNK as u64) {
                    let chunk = read_line(&mut reader, &mut line)?;
                    ensure!(
                        chunk["type"] == "chunk"
                            && chunk["owner"] == field["owner"]
                            && chunk["field"] == "value"
                            && chunk["index"] == index
                            && chunk["sha256"] == field["sha256"],
                        "Invalid App Server setting chunk"
                    );
                    let data =
                        STANDARD.decode(chunk["data"].as_str().context("Missing chunk data")?)?;
                    ensure!(
                        data.len() == CHUNK.min(size as usize - bytes.len()),
                        "Invalid chunk length"
                    );
                    bytes.extend(data);
                    digest.update(&line);
                    *counts.entry("chunk".into()).or_default() += 1;
                }
                ensure!(
                    field["sha256"] == format!("{:x}", Sha256::digest(&bytes)),
                    "Invalid setting digest"
                );
                bytes
            };
            backup.bytes += key.len() + raw.len();
            ensure!(
                backup.bytes <= MAX_SETTINGS,
                "App Server settings too large"
            );
            backup.insert(key, serde_json::from_slice(&raw)?)?;
        }
        ensure!(
            backup.git.is_some() || backup.queue.is_some() || !backup.inputs.is_empty(),
            "No App Server state in export"
        );
        Ok(backup)
    }

    fn insert(&mut self, key: &str, value: Value) -> Result<()> {
        let previous = match key {
            GIT => {
                ensure!(
                    value.is_null() || value.is_object(),
                    "Invalid App Server git metadata"
                );
                self.git.replace(value)
            }
            QUEUE => self.queue.replace(value),
            _ => {
                let message = key.strip_prefix(INPUT).context("Invalid input key")?;
                ensure!(
                    !message.is_empty()
                        && value["turn"].is_string()
                        && value["id"].is_string()
                        && value
                            .get("clientId")
                            .is_some_and(|v| v.is_null() || v.is_string()),
                    "Invalid input identity"
                );
                self.inputs.insert(message.to_owned(), value)
            }
        };
        ensure!(previous.is_none(), "Duplicate App Server setting");
        Ok(())
    }
}

fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> Result<Value> {
    line.clear();
    reader.take(MAX_LINE).read_until(b'\n', line)?;
    ensure!(
        line.ends_with(b"\n"),
        "Truncated or oversized export record"
    );
    Ok(serde_json::from_slice(line)?)
}

fn paused_queue(queue: Option<Value>) -> Result<(i64, Value)> {
    let Some(mut queue) = queue else {
        return Ok((0, Value::Null));
    };
    let revision = queue["revision"]
        .as_i64()
        .filter(|v| (0..i64::MAX).contains(v))
        .context("Invalid queue revision")?;
    let items = queue["items"].as_array().context("Invalid queue items")?;
    let mut ids = HashSet::new();
    ensure!(
        items.len() <= 100 && queue["paused"].is_boolean(),
        "Invalid App Server queue"
    );
    for item in items {
        let id = item["id"].as_str().context("Invalid submission ID")?;
        let metadata = &item["responsesapiClientMetadata"];
        ensure!(
            !id.is_empty()
                && ids.insert(id)
                && item["clientUserMessageId"].is_string()
                && item["input"]
                    .as_array()
                    .is_some_and(|parts| !parts.is_empty())
                && (metadata.is_null()
                    || metadata
                        .as_object()
                        .is_some_and(|m| m.values().all(Value::is_string))),
            "Invalid queued submission"
        );
    }
    let claim = &queue["claim"];
    ensure!(
        claim.is_null()
            || (claim["token"].is_string()
                && claim["id"].as_str().is_some_and(|id| ids.contains(id))),
        "Invalid queue claim"
    );
    let paused = !items.is_empty() || queue["paused"] == true;
    Ok((
        revision,
        json!({"items":queue["items"].take(), "paused":paused}),
    ))
}
