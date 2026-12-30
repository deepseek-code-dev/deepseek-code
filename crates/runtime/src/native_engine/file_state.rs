//! Files the model has read in a session and the state it saw, as in the
//! reference CLI: Edit and overwriting Write need a read, and fail when the
//! file has changed on disk since then. Kept per session under the runtime
//! directory, so a change made between turns is caught too.
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

mod codegraph;
pub(super) use codegraph::CodegraphViews;

/// Include content even in the sessionless fallback: coarse timestamps and
/// equal-length saves must not silently authorize a different version.
type Stamp = (u128, u64, String);
type Rejected = (String, String, usize);

fn stamp(path: &Path) -> Option<Stamp> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).ok()?;
    Some((modified, metadata.len(), format!("{:x}", hash.finalize())))
}

#[derive(Default)]
pub(super) struct FileState {
    seen: HashMap<String, Stamp>,
    pub(super) views: CodegraphViews,
    loaded: bool,
    pub(super) session: Option<crate::db::session_store::SessionDb>,
    /// The last patch whose hunk did not match: its text, file and hunk number.
    rejected: Option<Rejected>,
}

pub(super) fn store(root: &Path, session: &str) -> PathBuf {
    root.join("cache/file-state")
        .join(format!("{session}.json"))
}

impl FileState {
    /// Keep a patch that failed on one hunk, so that only the hunk is resent.
    pub fn record_patch(&mut self, input: &Value, result: &Value, store: Option<&Path>) {
        let error = &result["error"];
        // A malformed replacement (including an expanded one) is not a new patch.
        if error["kind"] == "parse" {
            return;
        }
        let rejected = (error["kind"] == "context_mismatch")
            .then(|| {
                let patch = input["patch"].as_str()?.to_owned();
                let path = error["path"].as_str()?.to_owned();
                Some((patch, path, error["hunk"].as_u64()? as usize))
            })
            .flatten();
        let Some(path) = store else {
            self.rejected = rejected;
            return;
        };
        if let Some(value) = rejected {
            if save_rejected(path, &value).is_ok() {
                return;
            }
        }
        let _ = std::fs::remove_file(path);
    }

    /// The whole patch for a call that resends one hunk. Everything after this
    /// (hooks, permissions, history) sees only the whole patch.
    pub fn whole_patch(&self, input: &Value, store: Option<&Path>) -> Option<Value> {
        let (path, hunk) = crate::tools::apply_patch::retried_hunk(input["patch"].as_str()?)?;
        // Never fall back to stale local state after another executor consumed it.
        let saved: Rejected;
        let (patch, rejected, number) = if let Some(store) = store {
            saved = serde_json::from_slice(&std::fs::read(store).ok()?).ok()?;
            &saved
        } else {
            self.rejected.as_ref()?
        };
        if path != rejected {
            return None;
        }
        let patch = crate::tools::apply_patch::with_hunk(patch, path, *number, &hunk)?;
        Some(serde_json::json!({ "patch": patch }))
    }

    /// Recognize only source fences whose numbered lines still match disk.
    /// Paths mentioned in call graphs or summaries are not read evidence.
    pub fn record_codegraph(&mut self, root: &Path, output: &str, store: Option<&Path>) {
        let Ok(root) = root.canonicalize() else {
            return;
        };
        let mut path = None;
        let mut in_source = false;
        let mut fence = false;
        let mut lines = Vec::<(usize, String)>::new();
        for line in output.lines() {
            if line == "**Source Code**" {
                in_source = true;
            }
            if !in_source {
                continue;
            }
            if !fence {
                if let Some(name) = codegraph::file_header(line) {
                    path = root
                        .join(name)
                        .canonicalize()
                        .ok()
                        .filter(|path| path.starts_with(&root));
                } else if line.starts_with("```") && path.is_some() {
                    fence = true;
                    lines.clear();
                }
                continue;
            }
            if line.starts_with("```") {
                if let Some(path) = path.take() {
                    if let Some(session) = &self.session {
                        let result = session.render_tracked_file(&path, |bytes| {
                            let text = std::str::from_utf8(&bytes)?;
                            let disk: Vec<_> = text.lines().collect();
                            anyhow::ensure!(
                                !lines.is_empty()
                                    && lines.iter().all(|(number, shown)| number
                                        .checked_sub(1)
                                        .and_then(|n| disk.get(n))
                                        .is_some_and(|actual| *actual == shown)),
                                "CodeGraph source changed"
                            );
                            Ok(())
                        });
                        if let Err(error) = result {
                            tracing::debug!(%error,"CodeGraph source did not grant edit access");
                        }
                        fence = false;
                        continue;
                    }
                    let before = stamp(&path);
                    if !lines.is_empty() {
                        if let Ok(text) = std::fs::read_to_string(&path) {
                            let disk: Vec<_> = text.lines().collect();
                            if lines.iter().all(|(number, shown)| {
                                *number > 0
                                    && disk.get(number - 1).is_some_and(|actual| *actual == shown)
                            }) && before.is_some()
                                && before == stamp(&path)
                            {
                                self.load(store);
                                self.seen
                                    .insert(path.to_string_lossy().into_owned(), before.unwrap());
                                self.save(store);
                            }
                        }
                    }
                }
                fence = false;
            } else if let Some((number, source)) = codegraph::numbered_line(line) {
                lines.push((number, source.into()));
            }
        }
    }

    fn load(&mut self, store: Option<&Path>) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        if let Some(saved) = store
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<HashMap<String, Stamp>>(&bytes).ok())
        {
            for (path, stamp) in saved {
                self.seen.entry(path).or_insert(stamp);
            }
        }
    }

    fn save(&self, store: Option<&Path>) {
        let Some(store) = store else { return };
        if let Some(parent) = store.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec(&self.seen) {
            let _ = std::fs::write(store, bytes);
        }
    }

    /// The model has now seen this file as it is on disk.
    pub fn record(&mut self, path: &Path, store: Option<&Path>) {
        self.record_matching(path, store, None);
    }

    /// Passive diagnostics and hooks can run between installation and this
    /// receipt. Never grant edit access to another writer's intervening save.
    pub fn record_matching(&mut self, path: &Path, store: Option<&Path>, expected: Option<&str>) {
        if let Some(session) = &self.session {
            let recorded = session.render_tracked_file(path, |bytes| {
                anyhow::ensure!(
                    expected.is_none_or(|hash| crate::tools::file_change::digest(&bytes) == hash),
                    "File changed after installation"
                );
                Ok(())
            });
            if let Err(error) = recorded {
                tracing::debug!(%error,"Could not record file state after write");
            }
            return;
        }
        self.load(store);
        if let Some(mut stamp) = stamp(path) {
            if let Some(hash) = expected {
                // Store the intended digest even on mismatch: a missing entry
                // could otherwise fall back to unversioned transcript history.
                stamp.2 = hash.to_owned();
            }
            self.seen.insert(path.to_string_lossy().into_owned(), stamp);
            self.save(store);
        }
    }

    /// A file tool changed this file from `before` to `after`. An exact edit may
    /// change a file the model has not read, or one that changed since: that is
    /// no Read of the whole file, so it must not allow a later overwrite.
    /// Returns whether the model knows the file as it is now.
    pub fn record_change(
        &mut self,
        path: &Path,
        store: Option<&Path>,
        before: Option<&str>,
        after: &str,
    ) -> bool {
        if let (Some(session), Some(before)) = (&self.session, before) {
            return session
                .advance_file_read(path, before, after)
                .unwrap_or_else(|error| {
                    tracing::debug!(%error, "Could not advance a file read");
                    false
                });
        }
        self.record_matching(path, store, Some(after));
        true
    }

    /// Why an Edit or overwriting Write of `path` must not run, if it must not.
    /// `history` lists files read in transcripts saved before stamps existed.
    pub fn check(
        &mut self,
        tool_name: &str,
        path: &Path,
        store: Option<&Path>,
        history: impl FnOnce() -> Vec<PathBuf>,
    ) -> Option<String> {
        if let Some(session) = &self.session {
            return session.check_file_write(path).err().map(|e| e.to_string());
        }
        if !path.is_file() {
            return None;
        }
        self.load(store);
        let key = path.to_string_lossy().into_owned();
        match self.seen.get(&key) {
            Some(seen) if stamp(path).as_ref() == Some(seen) => None,
            Some(_) => Some("File has been modified since read, either by the user or by a linter. Read it again before attempting to write it.".to_owned()),
            None if history().iter().any(|seen| seen == path) => { self.record(path, store); None }
            None => Some(if tool_name == "Write" {
                "File has not been read yet. Read it first before writing to it.".to_owned()
            } else {
                "File has not been read yet. Read it first before editing it.".to_owned()
            }),
        }
    }
}

// ToolScript runs in a separate process. Publish a complete, private file.
fn save_rejected(path: &Path, value: &Rejected) -> anyhow::Result<()> {
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, value)?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codegraph_requires_matching_source_and_preserves_external_change_protection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.rs");
        std::fs::write(&path, "first\nsecond\n").unwrap();
        let path = path.canonicalize().unwrap();
        let mut state = FileState::default();
        let source = "**Source Code**\n**`a.rs`** — symbol\n```rust\n1\tfirst\n2\tsecond\n```";
        state.record_codegraph(dir.path(), "**`a.rs`**\n1\tfirst", None);
        assert!(state.check("Edit", &path, None, Vec::new).is_some());
        state.record_codegraph(dir.path(), &source.replace("second", "stale"), None);
        assert!(state.check("Edit", &path, None, Vec::new).is_some());
        state.record_codegraph(dir.path(), source, None);
        assert!(state.check("Edit", &path, None, Vec::new).is_none());
        std::fs::write(&path, "external modification").unwrap();
        assert!(state
            .check("Edit", &path, None, Vec::new)
            .unwrap()
            .contains("modified since read"));
    }

    #[test]
    fn native_baseline_does_not_authorize_an_intervening_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let mut state = FileState::default();
        std::fs::write(&path, "old!").unwrap();
        state.record(&path, None);
        let modified = path.metadata().unwrap().modified().unwrap();
        std::fs::write(&path, "peer").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        state.record_matching(
            &path,
            None,
            Some(&crate::tools::file_change::digest(b"mine")),
        );
        assert!(state.check("Edit", &path, None, Vec::new).is_some());
    }

    #[test]
    fn edits_need_a_read_and_a_matching_disk_state_across_executors() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "one").unwrap();
        let saved = store(dir.path(), "s1");
        let mut state = FileState::default();
        assert!(state
            .check("Edit", &file, Some(&saved), Vec::new)
            .unwrap()
            .contains("not been read"));
        state.record(&file, Some(&saved));
        assert!(state.check("Edit", &file, Some(&saved), Vec::new).is_none());

        // A later turn's executor loads the saved state and sees the outside change.
        std::fs::write(&file, "changed by the user").unwrap();
        let mut next = FileState::default();
        assert!(next
            .check("Write", &file, Some(&saved), Vec::new)
            .unwrap()
            .contains("modified since read"));
        next.record(&file, Some(&saved));
        assert!(next.check("Write", &file, Some(&saved), Vec::new).is_none());

        // New files and reads from older transcripts are allowed.
        assert!(next
            .check("Write", &dir.path().join("new.txt"), Some(&saved), Vec::new)
            .is_none());
        let other = dir.path().join("b.txt");
        std::fs::write(&other, "x").unwrap();
        assert!(FileState::default()
            .check("Edit", &other, None, || vec![other.clone()])
            .is_none());
    }
}
