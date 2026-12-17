//! Persist safe retry events independently of the tracing subscriber.
use anyhow::Result;
use serde_json::Value;
use std::{
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

fn path(root: &Path, session: &str) -> Result<PathBuf> {
    let session = uuid::Uuid::parse_str(session)?;
    let directory = root.join("diagnostics/logs").join("request-attempts");
    Ok(directory.join(format!("{session}.jsonl")))
}

/// How the conversation's latest answered request reached the provider:
/// `websocket` or `http`. Looks at the end of the log only.
pub fn last_transport(root: &Path, session: &str) -> Option<String> {
    let mut file = std::fs::File::open(path(root, session).ok()?).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(256 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    tail.rsplit(|byte| *byte == b'\n').find_map(|line| {
        let event: Value = serde_json::from_slice(line).ok()?;
        event["transport"].as_str().map(str::to_owned)
    })
}

pub fn record(root: &Path, session: &str, event: &Value) -> Result<()> {
    let path = path(root, session)?;
    std::fs::create_dir_all(path.parent().expect("a file in the log directory"))?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    file.write_all(&line)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_last_transport_skips_events_without_one() {
        let root = tempfile::tempdir().unwrap();
        let session = uuid::Uuid::new_v4().to_string();
        assert_eq!(last_transport(root.path(), &session), None);
        for event in [
            json!({"outcome":"response_received","transport":"http"}),
            json!({"outcome":"response_received","transport":"websocket"}),
            json!({"outcome":"response_received"}),
            json!({"type":"request_turn_end"}),
        ] {
            record(root.path(), &session, &event).unwrap();
        }
        let last = last_transport(root.path(), &session);
        assert_eq!(last.as_deref(), Some("websocket"));
    }
}
