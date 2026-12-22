use super::{content_hash, trajectory_blob_ref, TRAJECTORY_BLOB_FIELDS};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Use the trajectory store's content references while a segment is still in
/// flight. Per-request accounting, reasoning and response data remain distinct.
#[derive(Default)]
pub struct PendingSnapshots {
    rows: Vec<Value>,
    headers: HashMap<String, Value>,
}

impl PendingSnapshots {
    pub fn observe(&mut self, mut snapshot: Value) {
        if let Some(object) = snapshot.as_object_mut() {
            for field in TRAJECTORY_BLOB_FIELDS {
                if object.get(field).is_some_and(|v| !v.is_null()) {
                    let value = object.remove(field).unwrap();
                    let hash = content_hash(&value.to_string());
                    self.headers.entry(hash.clone()).or_insert(value);
                    object.insert(trajectory_blob_ref(field), Value::String(hash));
                }
            }
        }
        if let Some(id) = snapshot["id"].as_str().filter(|id| !id.is_empty()) {
            if let Some(row) = self.rows.iter_mut().rev().find(|row| row["id"] == id) {
                *row = snapshot;
                return;
            }
        }
        self.rows.push(snapshot);
    }

    pub fn rows(&self) -> &[Value] {
        &self.rows
    }

    /// A cancelled executor can be aborted before it emits its final trace.
    /// Keep the last reported measurements; the host only observed the end.
    pub fn interrupt_running(&mut self, ended_at_ms: i64) {
        for row in &mut self.rows {
            if row["status"] == "running" {
                row["status"] = Value::from("interrupted");
                row["endedAt"] = Value::from(ended_at_ms);
            }
        }
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.headers.clear();
    }

    /// Inline the first occurrence of each blob so the batch is self-contained
    /// even for recovery in a new session store.
    pub fn for_storage(&self) -> Vec<Value> {
        let mut rows = self.rows.clone();
        let mut emitted = HashSet::new();
        for row in &mut rows {
            self.restore(row, |hash| emitted.insert(hash.to_owned()));
        }
        rows
    }

    pub(crate) fn latest_completed(&self) -> Option<Value> {
        let mut row = self
            .rows
            .iter()
            .rev()
            .find(|s| s["status"] == "completed")?
            .clone();
        self.restore(&mut row, |_| true);
        Some(row)
    }

    fn restore(&self, row: &mut Value, mut include: impl FnMut(&str) -> bool) {
        let Some(object) = row.as_object_mut() else {
            return;
        };
        for field in TRAJECTORY_BLOB_FIELDS {
            let key = trajectory_blob_ref(field);
            if let Some(header) = object
                .get(&key)
                .and_then(Value::as_str)
                .filter(|hash| include(hash))
                .and_then(|hash| self.headers.get(hash))
            {
                object.remove(&key);
                object.insert(field.to_string(), header.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interrupt_running_preserves_terminal_requests_and_reported_fields() {
        let mut pending = PendingSnapshots::default();
        let complete = json!({"id":"a", "status":"completed", "endedAt":3, "totalTokens":18});
        let failure = json!({"id":"b", "status":"error", "endedAt":4, "error":"provider"});
        let active = json!({"id":"c", "status":"running", "inputTokens":7});
        for row in [&complete, &failure, &active] {
            pending.observe(row.clone());
        }
        pending.interrupt_running(8);
        pending.interrupt_running(9);
        assert_eq!(
            pending.for_storage(),
            vec![
                complete,
                failure,
                json!({"id":"c", "status":"interrupted", "endedAt":8, "inputTokens":7})
            ]
        );
    }
}
