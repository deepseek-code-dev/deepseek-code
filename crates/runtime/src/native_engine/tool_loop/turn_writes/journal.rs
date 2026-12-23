//! File receipts of a ToolScript owner, for the turn that started it. The owner
//! is a separate process, so its own list of writes never reaches that turn.
//! Holds paths only: no file content, tool arguments or shell output.
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

const FILE: &str = "files.jsonl";
const MAX_ENTRIES: usize = 1024;

/// Appends each path once. A line is written before the script can see the
/// result, so a failed or stopped script keeps the receipts of what it wrote.
pub(super) struct Writer {
    path: PathBuf,
    seen: HashSet<(String, bool)>,
}

impl Writer {
    pub(super) fn new(job: &Path) -> Self {
        Self {
            path: job.join(FILE),
            seen: HashSet::new(),
        }
    }

    pub(super) fn append(&mut self, path: &Value, written: bool) {
        let Some(path) = path.as_str().filter(|path| !path.is_empty()) else {
            return;
        };
        if self.seen.len() == MAX_ENTRIES || !self.seen.insert((path.to_owned(), written)) {
            return;
        }
        let line = format!("{}\n", json!({"path": path, "written": written}));
        let result = crate::fs::private_append(&self.path)
            .and_then(|mut file| file.write_all(line.as_bytes()));
        if let Err(error) = result {
            tracing::warn!("Could not record a ToolScript file receipt: {error}");
        }
    }
}

pub(super) struct Entry {
    pub(super) path: Value,
    pub(super) written: bool,
}

/// Reads what a job has added since the last call, also while it runs.
pub(super) struct Reader {
    path: PathBuf,
    offset: u64,
}

impl Reader {
    pub(super) fn new(job: &Path) -> Self {
        Self {
            path: job.join(FILE),
            offset: 0,
        }
    }

    pub(super) fn poll(&mut self) -> Vec<Entry> {
        let mut text = Vec::new();
        let read = std::fs::File::open(&self.path).and_then(|mut file| {
            file.seek(SeekFrom::Start(self.offset))?;
            file.read_to_end(&mut text)
        });
        // Most scripts write nothing and have no file.
        if read.is_err() {
            return Vec::new();
        }
        // The owner may be in the middle of a line.
        let complete = text.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        self.offset += complete as u64;
        text[..complete]
            .split(|b| *b == b'\n')
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .map(|mut entry| Entry {
                written: entry["written"] == true,
                path: entry["path"].take(),
            })
            .collect()
    }
}
