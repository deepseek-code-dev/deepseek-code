//! Conflict-checked turn checkpoints. Ignored files and repository metadata are never backed up.
use super::observed_changes;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};
const MAX_BYTES: usize = 64 * 1024 * 1024;

pub struct Capture {
    data_root: PathBuf,
    session_id: String,
    message_id: String,
    workspace: PathBuf,
    /// Makes the file tools keep what they replace while the turn runs.
    replaced: crate::tools::file_change::Replaced,
    /// Content before the turn's first edit of each file.
    originals: BTreeMap<String, Option<Vec<u8>>>,
    tracked: BTreeMap<String, Option<String>>,
    /// Every version of a tracked file that this turn is known to have left.
    versions: BTreeMap<String, BTreeSet<Option<String>>>,
    conflict: Option<String>,
}
impl Capture {
    /// Attribute only successful native writes. A failed compound Bash call
    /// may still have committed one or more earlier bridge operations.
    pub fn record_result(&mut self, name: &str, output: &str, failed: bool) -> Result<()> {
        if !matches!(
            name,
            "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "ApplyPatch" | "Bash"
        ) || (failed && name != "Bash")
        {
            return Ok(());
        }
        let native = output.contains("\"file_tool_results\"");
        if name == "Bash" && !native && !output.contains(observed_changes::FIELD) {
            return Ok(());
        }
        let output = output.strip_prefix("Error: ").unwrap_or(output);
        let output = output
            .strip_prefix('[')
            .and_then(|s| s.split_once("] "))
            .map_or(output, |(_, body)| body);
        // Error coaching can follow the structured result. Only consume the
        // first top-level object, never JSON embedded in shell stdout.
        let result =
            match serde_json::Value::deserialize(&mut serde_json::Deserializer::from_str(output)) {
                Ok(result) => result,
                // The command wrote nothing through the file tools.
                Err(_) if name == "Bash" && !native => return Ok(()),
                Err(error) => return Err(error.into()),
            };
        if name == "Bash" {
            if let Some(entries) = result["file_tool_results"].as_array() {
                for entry in entries {
                    self.record_native(
                        entry["tool_name"].as_str().unwrap_or_default(),
                        &entry["result"],
                    )?;
                }
            }
            self.record_observed(&result[observed_changes::FIELD]);
            return Ok(());
        }
        self.record_native(name, &result)
    }

    /// A formatter often rewrites a file right after an edit. Accept that only
    /// for a file this turn already edited, and only when the command started
    /// from a version the turn left. Whatever else changed during the command
    /// may be someone else's work and is never recorded.
    fn record_observed(&mut self, observed: &serde_json::Value) {
        use crate::tools::file_change::Baseline;
        for file in observed["files"].as_array().into_iter().flatten() {
            let Some(path) = file["path"].as_str() else {
                continue;
            };
            let Ok(baseline) = serde_json::from_value::<Baseline>(file["baseline"].clone()) else {
                continue;
            };
            let Ok(name) = self.relative(path) else {
                continue;
            };
            if let Some(versions) = self.versions.get_mut(&name) {
                if versions.contains(&baseline.before) {
                    versions.insert(baseline.after);
                }
            }
        }
    }

    fn record_native(&mut self, name: &str, result: &serde_json::Value) -> Result<()> {
        use crate::tools::file_change::Baseline;
        if result["success"] == false {
            return Ok(());
        }
        if name == "ApplyPatch" && result["success"] == true {
            for entry in result["applied"]
                .as_array()
                .context("Missing applied paths")?
            {
                let path = entry["path"].as_str().context("Missing patch path")?;
                let baseline: Baseline = serde_json::from_value(entry["baseline"].clone())?;
                if let Some(to) = entry["destination"].as_str() {
                    self.record_path(path, baseline.before, None)?;
                    self.record_path(to, None, baseline.after)?;
                } else {
                    self.record_path(path, baseline.before, baseline.after)?;
                }
            }
        } else if matches!(name, "Write" | "Edit" | "MultiEdit" | "NotebookEdit") {
            let change = &result["file_change"];
            if change["verified"] == true && change["baseline"].is_object() {
                let baseline: Baseline = serde_json::from_value(change["baseline"].clone())?;
                self.record_path(
                    change["path"].as_str().context("Missing edit path")?,
                    baseline.before,
                    baseline.after,
                )?;
            }
        }
        Ok(())
    }

    /// The name of a file inside the workspace, with `/` on every platform.
    fn relative(&self, raw: &str) -> Result<String> {
        let path = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            self.workspace.join(raw)
        };
        no_links(&path)?;
        let mut ancestor = path.as_path();
        let mut suffix = Vec::new();
        while !ancestor.exists() {
            suffix.push(
                ancestor
                    .file_name()
                    .context("Invalid checkpoint target")?
                    .to_os_string(),
            );
            ancestor = ancestor
                .parent()
                .context("No existing checkpoint ancestor")?;
        }
        let mut normalized = ancestor.canonicalize()?;
        for part in suffix.into_iter().rev() {
            normalized.push(part);
        }
        let relative = normalized
            .strip_prefix(&self.workspace)
            .context("File edit is outside checkpoint workspace")?;
        let relative = relative.to_str().context("Checkpoint path is not UTF-8")?;
        let relative = relative.replace(std::path::MAIN_SEPARATOR, "/");
        scoped(&self.workspace, &relative)?;
        Ok(relative)
    }

    fn record_path(
        &mut self,
        raw: &str,
        before: Option<String>,
        after: Option<String>,
    ) -> Result<()> {
        let relative = self.relative(raw)?;
        if !self.tracked.contains_key(&relative) {
            // Taken at the edit itself, so an earlier change by the user is
            // part of what a rewind returns to.
            let original = before.as_deref().map(|digest| self.replaced.get(digest));
            if original.as_ref().is_some_and(Option::is_none) {
                self.conflict = Some(relative.clone());
                anyhow::bail!(
                    "{relative} was too large to back up (64 MiB per turn); rewind disabled for this turn"
                );
            }
            self.originals.insert(relative.clone(), original.flatten());
            self.tracked.insert(relative.clone(), before.clone());
        }
        let versions = self.versions.entry(relative.clone()).or_default();
        let expected = self.tracked.get_mut(&relative).context("Untracked edit")?;
        if *expected != before && !versions.contains(&before) {
            self.conflict = Some(relative.clone());
            anyhow::bail!(
                "File changed outside native edits: {relative}; rewind disabled for this turn"
            );
        }
        versions.extend([before, after.clone()]);
        *expected = after;
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    pub session_id: String,
    pub message_id: String,
    pub workspace: PathBuf,
    pub created_at: String,
    pub changes: Vec<Change>,
    #[serde(default)]
    pub restored: bool,
}
#[derive(Debug, Serialize)]
pub struct RestorePreview {
    pub id: String,
    pub paths: Vec<String>,
    pub conflicts: Vec<String>,
    pub restored: bool,
}
pub(crate) fn no_links(path: &Path) -> Result<()> {
    let mut cursor = PathBuf::new();
    for component in path.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) || !cursor.is_absolute() {
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(metadata) => {
                #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
                let mut link = metadata.file_type().is_symlink();
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    link |= metadata.file_attributes() & 0x400 != 0;
                }
                #[cfg(target_os = "macos")]
                if link && matches!(cursor.to_str(), Some("/var" | "/tmp" | "/etc")) {
                    // Only the OS root aliases are allowed. Workspace symlinks
                    // remain rejected, including links within these directories.
                    let expected = Path::new("/private").join(cursor.strip_prefix("/")?);
                    if cursor.canonicalize().is_ok_and(|actual| actual == expected) {
                        link = false;
                    }
                }
                ensure!(
                    !link,
                    "Checkpoint refuses symlink/junction: {}",
                    cursor.display()
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Inspecting checkpoint path {}", cursor.display()))
            }
        }
    }
    Ok(())
}
fn scoped(workspace: &Path, name: &str) -> Result<PathBuf> {
    let relative = Path::new(name);
    ensure!(
        !name.is_empty()
            && relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "Invalid checkpoint relative path"
    );
    ensure!(
        !relative.components().any(|part| part
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(".git")),
        "Repository metadata is excluded"
    );
    let path = workspace.join(relative);
    no_links(&path)?;
    Ok(path)
}
/// The repository a workspace belongs to. Read from disk, since iOS cannot
/// start `git`.
fn repository(workspace: &Path) -> Option<&Path> {
    workspace.ancestors().find(|dir| dir.join(".git").exists())
}

/// The rules of `.git/info/exclude`, which linked worktrees share.
fn exclude_file(root: &Path) -> PathBuf {
    let mut dir = root.join(".git");
    if let Ok(link) = fs::read_to_string(&dir) {
        if let Some(target) = link.trim().strip_prefix("gitdir: ") {
            dir = root.join(target);
        }
    }
    if let Ok(common) = fs::read_to_string(dir.join("commondir")) {
        dir = dir.join(common.trim());
    }
    dir.join("info/exclude")
}

/// Whether Git ignores `path`, tracked or not. Such files are never backed up.
fn ignored(root: &Path, path: &Path) -> bool {
    use ignore::gitignore::{Gitignore, GitignoreBuilder};
    let Ok(relative) = path.strip_prefix(root) else {
        return true;
    };
    let mut general = GitignoreBuilder::new(root);
    general.add(exclude_file(root));
    // The narrowest file decides, and nothing below an ignored folder returns.
    let mut rules = vec![Gitignore::global().0];
    rules.extend(general.build());
    let mut current = root.to_owned();
    for part in relative.components() {
        if current.join(".gitignore").is_file() {
            rules.push(Gitignore::new(current.join(".gitignore")).0);
        }
        current.push(part);
        let decided = rules
            .iter()
            .rev()
            .map(|rules| rules.matched(&current, current != path))
            .find(|found| !found.is_none());
        if decided.is_some_and(|found| found.is_ignore()) {
            return true;
        }
    }
    false
}
pub fn capture(
    data_root: &Path,
    session_id: &str,
    message_id: &str,
    workspace: &Path,
) -> Result<Capture> {
    ensure!(
        workspace.is_absolute(),
        "Checkpoint workspace must be absolute"
    );
    no_links(workspace)?;
    let workspace = workspace.canonicalize()?;
    let data_root = if data_root.exists() {
        data_root.canonicalize()?
    } else {
        data_root.to_owned()
    };
    ensure!(
        repository(&workspace).is_some(),
        "Checkpoint requires a Git worktree"
    );
    Ok(Capture {
        data_root,
        session_id: session_id.into(),
        message_id: message_id.into(),
        workspace,
        replaced: crate::tools::file_change::Replaced::new(MAX_BYTES),
        originals: BTreeMap::new(),
        tracked: BTreeMap::new(),
        versions: BTreeMap::new(),
        conflict: None,
    })
}
fn dir(root: &Path, session: &str) -> Result<PathBuf> {
    ensure!(
        uuid::Uuid::parse_str(session).is_ok(),
        "Invalid checkpoint session ID"
    );
    Ok(root.join("tasks/checkpoints").join(session))
}
fn save(root: &Path, checkpoint: &Checkpoint) -> Result<()> {
    let dir = dir(root, &checkpoint.session_id)?;
    fs::create_dir_all(&dir)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer(&mut temporary, checkpoint)?;
    temporary.flush()?;
    temporary
        .persist(dir.join(format!("{}.json", checkpoint.id)))
        .map_err(|error| error.error)?;
    Ok(())
}
pub fn finish(capture: Capture) -> Result<Checkpoint> {
    if let Some(path) = capture.conflict {
        anyhow::bail!("Cannot rewind across an external edit: {path}");
    }
    let root = repository(&capture.workspace).context("Checkpoint requires a Git worktree")?;
    let mut changes = Vec::new();
    for (name, expected) in capture.tracked {
        let original = capture.originals.get(&name).and_then(Option::as_ref);
        let path = scoped(&capture.workspace, &name)?;
        let excluded = path.starts_with(&capture.data_root) || ignored(root, &path);
        ensure!(
            !excluded || expected.is_none(),
            "{name} is ignored by Git and has no backup, so this turn's code cannot be rewound"
        );
        let final_bytes = if excluded { None } else { current(&path)? };
        let final_bytes = final_bytes.as_ref();
        let digest = final_bytes.map(|bytes| crate::tools::file_change::digest(bytes));
        let ours = |versions: &BTreeSet<_>| versions.contains(&digest);
        ensure!(
            digest == expected || capture.versions.get(&name).is_some_and(ours),
            "{name} was changed by something else after dcl edited it, so this turn's code cannot be rewound"
        );
        if original != final_bytes {
            changes.push(Change {
                before: original.map(|value| STANDARD.encode(value)),
                after: final_bytes.map(|value| STANDARD.encode(value)),
                path: name,
            });
        }
    }
    let checkpoint = Checkpoint {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: capture.session_id,
        message_id: capture.message_id,
        workspace: capture.workspace,
        created_at: chrono::Utc::now().to_rfc3339(),
        changes,
        restored: false,
    };
    save(&capture.data_root, &checkpoint)?;
    Ok(checkpoint)
}
pub fn list(root: &Path, session: &str) -> Result<Vec<Checkpoint>> {
    let dir = dir(root, session)?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|s| s.to_str()) == Some("json") {
            result.push(serde_json::from_slice::<Checkpoint>(&fs::read(path)?)?);
        }
    }
    result.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(result)
}
pub fn get(root: &Path, session: &str, id: &str) -> Result<Checkpoint> {
    ensure!(uuid::Uuid::parse_str(id).is_ok(), "Invalid checkpoint ID");
    let checkpoint: Checkpoint =
        serde_json::from_slice(&fs::read(dir(root, session)?.join(format!("{id}.json")))?)?;
    ensure!(
        checkpoint.session_id == session && checkpoint.id == id,
        "Checkpoint identity mismatch"
    );
    Ok(checkpoint)
}
/// Lines added and removed by a change, as its diff counts them.
pub fn line_counts(change: &Change) -> Result<(usize, usize)> {
    let text = |value: &Option<String>| -> Result<String> {
        Ok(bytes(value)?
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default())
    };
    let (before, after) = (text(&change.before)?, text(&change.after)?);
    let patch = diffy::create_patch(&before, &after);
    let mut counts = (0, 0);
    for line in patch.hunks().iter().flat_map(|hunk| hunk.lines()) {
        match line {
            diffy::Line::Insert(_) => counts.0 += 1,
            diffy::Line::Delete(_) => counts.1 += 1,
            diffy::Line::Context(_) => {}
        }
    }
    Ok(counts)
}
fn bytes(value: &Option<String>) -> Result<Option<Vec<u8>>> {
    value
        .as_ref()
        .map(|value| STANDARD.decode(value).map_err(Into::into))
        .transpose()
}
fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_BYTES,
        "File exceeds checkpoint 64 MiB limit: {}",
        path.display()
    );
    Ok(bytes)
}
fn current(path: &Path) -> Result<Option<Vec<u8>>> {
    if !path.exists() {
        return Ok(None);
    }
    match read_bounded(path) {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .map(|error| error.kind())
                == Some(std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}
pub fn preview(root: &Path, session: &str, id: &str) -> Result<RestorePreview> {
    let checkpoint = get(root, session, id)?;
    no_links(&checkpoint.workspace)?;
    let mut conflicts = Vec::new();
    for change in &checkpoint.changes {
        let path = scoped(&checkpoint.workspace, &change.path)?;
        if current(&path)?
            != bytes(if checkpoint.restored {
                &change.before
            } else {
                &change.after
            })?
        {
            conflicts.push(change.path.clone());
        }
    }
    Ok(RestorePreview {
        id: checkpoint.id,
        paths: checkpoint
            .changes
            .iter()
            .map(|change| change.path.clone())
            .collect(),
        conflicts,
        restored: checkpoint.restored,
    })
}
/// Apply the inverse as one checked plan. ApplyPatch validates every endpoint
/// again before commit, creates missing paths exclusively and only undoes
/// installed files it still owns if a later write fails.
fn apply_checkpoint(checkpoint: &Checkpoint, undo_restore: bool) -> Result<()> {
    use crate::tools::apply_patch_apply::apply_plan;
    use crate::tools::apply_patch_fs::{DiskChange, DiskPlan, TrustedRoots};

    let roots = TrustedRoots::new(&checkpoint.workspace, &[])?;
    let mut changes = Vec::new();
    for change in &checkpoint.changes {
        let raw_path = change.path.clone();
        scoped(&checkpoint.workspace, &raw_path)?;
        let (old, new) = if undo_restore {
            (bytes(&change.before)?, bytes(&change.after)?)
        } else {
            (bytes(&change.after)?, bytes(&change.before)?)
        };
        changes.push(match old {
            None => DiskChange::Add {
                path: roots.revalidate_new(&raw_path)?,
                raw_path,
                contents: new.context("Invalid empty checkpoint change")?,
            },
            Some(old_contents) => {
                let (path, mode) = roots.revalidate_existing(&raw_path)?;
                match new {
                    Some(new_contents) => DiskChange::Update {
                        path,
                        raw_path,
                        old_contents,
                        new_contents,
                        mode,
                    },
                    None => DiskChange::Delete {
                        path,
                        raw_path,
                        old_contents,
                        mode,
                    },
                }
            }
        });
    }
    let plan = DiskPlan {
        changes,
        warnings: Vec::new(),
    };
    let report = apply_plan(&roots, &plan, Default::default());
    ensure!(
        report.succeeded(),
        "Checkpoint install failed: {:?}; unrestored: {:?}; warnings: {:?}",
        report.error,
        report.unrestored,
        report.warnings
    );
    for warning in report.warnings {
        tracing::warn!(%warning, "Checkpoint cleanup");
    }
    Ok(())
}

pub fn restore(root: &Path, session: &str, id: &str) -> Result<RestorePreview> {
    let report = preview(root, session, id)?;
    ensure!(!report.restored, "Checkpoint was already restored");
    ensure!(
        report.conflicts.is_empty(),
        "Files changed after this checkpoint; refusing overwrite: {}",
        report.conflicts.join(", ")
    );
    let mut checkpoint = get(root, session, id)?;
    ensure!(!checkpoint.restored, "Checkpoint was already restored");
    apply_checkpoint(&checkpoint, false)?;
    checkpoint.restored = true;
    if let Err(error) = save(root, &checkpoint) {
        apply_checkpoint(&checkpoint, true)
            .context("Checkpoint state could not be saved and rollback failed")?;
        return Err(error)
            .context("Checkpoint state could not be saved; file restoration rolled back");
    }
    preview(root, session, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    #[test]
    fn line_counts_follow_the_diff() {
        let change = Change {
            path: "app.py".into(),
            before: Some(STANDARD.encode("def greet():\n    return \"hi\"\n")),
            after: Some(STANDARD.encode(
                "def greet():\n    return \"hello\"\n\n\ndef bye():\n    return \"bye\"\n",
            )),
        };
        assert_eq!(line_counts(&change).unwrap(), (5, 1));
        let created = Change {
            path: "new.txt".into(),
            before: None,
            after: Some(STANDARD.encode("a\nb\n")),
        };
        assert_eq!(line_counts(&created).unwrap(), (2, 0));
    }
    fn fixture() -> (tempfile::TempDir, tempfile::TempDir, String) {
        let work = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        assert!(Command::new("git")
            .args(["init", "--quiet"])
            .arg(work.path())
            .status()
            .unwrap()
            .success());
        (work, data, uuid::Uuid::new_v4().to_string())
    }
    #[test]
    fn native_baseline_chain_preserves_dirty_bytes_and_failed_bash_bridge_writes() {
        let (work, data, session) = fixture();
        let path = work.path().join("dirty");
        fs::write(&path, "user work\r\none\r\n").unwrap();
        let mut turn = capture(data.path(), &session, "edit", work.path()).unwrap();
        let cwd = work.path().to_str().unwrap();
        let edit = crate::tools::execute_tool(
            "Edit",
            serde_json::json!({"file_path":"dirty","old_string":"one","new_string":"two"}),
            cwd,
        )
        .unwrap();
        turn.record_result("Edit", &edit.to_string(), false)
            .unwrap();
        let batch = crate::tools::execute_tool(
            "MultiEdit",
            serde_json::json!({"file_path":"dirty","edits":[{"old_string":"two","new_string":"three"}]}),
            cwd,
        ).unwrap();
        let bash = serde_json::json!({"success":false,"file_tool_results":[{"tool_name":"MultiEdit","result":batch}]});
        turn.record_result("Bash", &format!("Error: {bash}"), true)
            .unwrap();
        let checkpoint = finish(turn).unwrap();
        assert_eq!(checkpoint.changes.len(), 1);
        assert_eq!(fs::read(&path).unwrap(), b"user work\r\nthree\r\n");
        restore(data.path(), &session, &checkpoint.id).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"user work\r\none\r\n");
    }

    #[test]
    fn native_baseline_refuses_external_edits_before_between_and_after_writes() {
        for at in 0..=2 {
            let (work, data, session) = fixture();
            let path = work.path().join("file");
            fs::write(&path, "user: a").unwrap();
            let mut turn = capture(data.path(), &session, "edit", work.path()).unwrap();
            for (i, (old, new)) in [("a", "b"), ("b", "c")].into_iter().enumerate() {
                if at == i {
                    fs::write(&path, format!("peer: {old}")).unwrap();
                }
                let edit = crate::tools::execute_tool(
                    "Edit",
                    serde_json::json!({"file_path":"file","old_string":old,"new_string":new}),
                    work.path().to_str().unwrap(),
                )
                .unwrap();
                assert_eq!(edit["success"], true);
                let recorded = turn.record_result("Edit", &edit.to_string(), false);
                // Before the first edit it is simply what the edit replaced.
                assert_eq!(recorded.is_err(), at == 1 && i == 1);
            }
            if at == 2 {
                fs::write(&path, "peer: c").unwrap();
            }
            if at == 0 {
                let checkpoint = finish(turn).unwrap();
                restore(data.path(), &session, &checkpoint.id).unwrap();
                assert_eq!(fs::read_to_string(&path).unwrap(), "peer: a");
                continue;
            }
            assert!(finish(turn).is_err());
            assert!(list(data.path(), &session).unwrap().is_empty());
            assert_eq!(fs::read_to_string(&path).unwrap(), "peer: c");
        }
    }

    /// What a foreground Bash call reports about files that changed while it ran.
    fn observed(path: &str, kind: &str, before: &str, after: Option<&str>) -> String {
        let digest = |text: &str| crate::tools::file_change::digest(text.as_bytes());
        serde_json::json!({"stdout":"","observed_file_changes":{"files":[{
            "path":path,"kind":kind,
            "baseline":{"before":digest(before),"after":after.map(digest)}
        }]}})
        .to_string()
    }

    fn edit(turn: &mut Capture, old: &str, new: &str) -> Result<()> {
        let result = crate::tools::execute_tool(
            "Edit",
            serde_json::json!({"file_path":"file","old_string":old,"new_string":new}),
            turn.workspace.to_str().unwrap(),
        )?;
        turn.record_result("Edit", &result.to_string(), false)
    }

    #[test]
    fn a_formatter_run_after_an_edit_keeps_the_turn_rewindable() {
        let (work, data, session) = fixture();
        let path = work.path().join("file");
        fs::write(&path, "a").unwrap();
        let mut turn = capture(data.path(), &session, "edit", work.path()).unwrap();
        edit(&mut turn, "a", "b").unwrap();
        fs::write(&path, "b\n").unwrap();
        turn.record_result(
            "Bash",
            &observed("file", "modified", "b", Some("b\n")),
            false,
        )
        .unwrap();
        // Another edit continues from the formatted version, then a failed
        // command rewrites that one too.
        edit(&mut turn, "b", "c").unwrap();
        fs::write(&path, "c;\n").unwrap();
        let failed = format!(
            "Error: {}",
            observed("file", "modified", "c\n", Some("c;\n"))
        );
        turn.record_result("Bash", &failed, true).unwrap();
        let checkpoint = finish(turn).unwrap();
        assert_eq!(checkpoint.changes.len(), 1);
        restore(data.path(), &session, &checkpoint.id).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "a");
    }

    #[test]
    fn a_command_that_deletes_an_edited_file_can_be_rewound() {
        let (work, data, session) = fixture();
        let path = work.path().join("file");
        fs::write(&path, "a").unwrap();
        let mut turn = capture(data.path(), &session, "edit", work.path()).unwrap();
        edit(&mut turn, "a", "b").unwrap();
        fs::remove_file(&path).unwrap();
        turn.record_result("Bash", &observed("file", "deleted", "b", None), false)
            .unwrap();
        let checkpoint = finish(turn).unwrap();
        restore(data.path(), &session, &checkpoint.id).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "a");
    }

    #[test]
    fn a_command_cannot_claim_other_files_or_versions_the_turn_did_not_leave() {
        let (work, data, session) = fixture();
        fs::write(work.path().join("file"), "a").unwrap();
        fs::write(work.path().join("other"), "user").unwrap();
        let start = || {
            fs::write(work.path().join("file"), "a").unwrap();
            let mut turn = capture(data.path(), &session, "edit", work.path()).unwrap();
            edit(&mut turn, "a", "b").unwrap();
            turn
        };
        // A file the turn never edited stays out of the checkpoint.
        let mut turn = start();
        turn.record_result(
            "Bash",
            &observed("other", "modified", "x", Some("user")),
            false,
        )
        .unwrap();
        let names: Vec<_> = finish(turn).unwrap().changes;
        assert_eq!(names.iter().map(|c| &*c.path).collect::<Vec<_>>(), ["file"]);
        // The user saved the file before the command started.
        let mut turn = start();
        fs::write(work.path().join("file"), "peer\n").unwrap();
        turn.record_result(
            "Bash",
            &observed("file", "modified", "peer", Some("peer\n")),
            false,
        )
        .unwrap();
        let error = finish(turn).unwrap_err().to_string();
        assert!(
            error.starts_with("file was changed by something else"),
            "{error}"
        );
        // Or changed it again after the command.
        let mut turn = start();
        turn.record_result(
            "Bash",
            &observed("file", "modified", "b", Some("b\n")),
            false,
        )
        .unwrap();
        fs::write(work.path().join("file"), "b\npeer").unwrap();
        assert!(finish(turn).is_err());
    }

    #[test]
    fn unreadable_plain_bash_output_is_not_an_error() {
        let (work, data, session) = fixture();
        let mut turn = capture(data.path(), &session, "edit", work.path()).unwrap();
        turn.record_result("Bash", "cut off: observed_file_changes", false)
            .unwrap();
        assert!(finish(turn).unwrap().changes.is_empty());
    }

    /// The project around an edit must not decide whether it can be undone.
    #[test]
    fn a_large_project_and_a_subfolder_still_get_a_checkpoint() {
        let (work, data, session) = fixture();
        let folder = work.path().join("sub");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("a.txt"), "one\r\ntwo\r\n").unwrap();
        fs::File::create(folder.join("huge.bin"))
            .unwrap()
            .set_len(MAX_BYTES as u64 + 1)
            .unwrap();
        let mut turn = capture(data.path(), &session, "edit", &folder).unwrap();
        let edit = crate::tools::execute_tool(
            "Edit",
            serde_json::json!({"file_path":"a.txt","old_string":"two","new_string":"2"}),
            folder.to_str().unwrap(),
        )
        .unwrap();
        turn.record_result("Edit", &edit.to_string(), false)
            .unwrap();
        let checkpoint = finish(turn).unwrap();
        restore(data.path(), &session, &checkpoint.id).unwrap();
        assert_eq!(fs::read(folder.join("a.txt")).unwrap(), b"one\r\ntwo\r\n");
    }

    #[test]
    fn ignored_files_match_git() {
        let (work, _data, _session) = fixture();
        let root = work.path();
        fs::create_dir_all(root.join("sub/build")).unwrap();
        fs::create_dir_all(root.join("logs")).unwrap();
        fs::write(
            root.join(".gitignore"),
            "*.log\nbuild/\n/top\nlogs/*\n!logs/keep\n",
        )
        .unwrap();
        fs::write(root.join("sub/.gitignore"), "!kept.log\nlocal\n").unwrap();
        fs::write(root.join(".git/info/exclude"), "private\n").unwrap();
        for name in [
            "a.rs",
            "a.log",
            "top",
            "sub/top",
            "sub/kept.log",
            "sub/other.log",
            "sub/local",
            "local",
            "sub/build/a.rs",
            "logs/a",
            "logs/keep",
            "private",
            "sub/private",
        ] {
            fs::write(root.join(name), "x").unwrap();
            let status = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["check-ignore", "--quiet", "--no-index", name])
                .status()
                .unwrap();
            assert_eq!(ignored(root, &root.join(name)), status.success(), "{name}");
        }
    }

    #[test]
    fn an_edit_over_the_limit_leaves_no_checkpoint() {
        let (work, data, session) = fixture();
        let mut turn = capture(data.path(), &session, "edit", work.path()).unwrap();
        let error = turn
            .record_path("big", Some("unkept".into()), None)
            .unwrap_err();
        assert!(error.to_string().contains("too large"), "{error}");
        assert!(finish(turn).is_err());
    }

    #[test]
    fn failed_tool_and_plain_bash_cannot_claim_external_writes() {
        let (work, data, session) = fixture();
        let mut turn = capture(data.path(), &session, "edit", work.path()).unwrap();
        fs::write(work.path().join("other"), "user work").unwrap();
        turn.record_result("Edit", "Error: failed", true).unwrap();
        turn.record_result("Bash", r#"{"stdout":"git restore other"}"#, false)
            .unwrap();
        assert!(finish(turn).unwrap().changes.is_empty());
    }

    #[test]
    fn restores_changes_new_files_deletions_and_preserves_ignored() {
        let (work, data, session) = fixture();
        fs::write(work.path().join("中文.txt"), "before").unwrap();
        fs::write(work.path().join("deleted.txt"), "restore").unwrap();
        fs::write(work.path().join(".gitignore"), "secret.env\n").unwrap();
        fs::write(work.path().join("secret.env"), "private").unwrap();
        // Track the deletion so git still lists it after deletion.
        assert!(Command::new("git")
            .arg("-C")
            .arg(work.path())
            .args(["add", "."])
            .status()
            .unwrap()
            .success());
        let mut before = capture(data.path(), &session, "message", work.path()).unwrap();
        let hash = |s: &str| Some(crate::tools::file_change::digest(s.as_bytes()));
        for text in ["before", "restore"] {
            crate::tools::file_change::Replaced::keep(text.as_bytes());
        }
        before
            .record_path("中文.txt", hash("before"), hash("after"))
            .unwrap();
        before
            .record_path("deleted.txt", hash("restore"), None)
            .unwrap();
        before.record_path("new.txt", None, hash("new")).unwrap();
        fs::write(work.path().join("unrelated.txt"), "other agent").unwrap();
        fs::write(work.path().join("中文.txt"), "after").unwrap();
        fs::remove_file(work.path().join("deleted.txt")).unwrap();
        fs::write(work.path().join("new.txt"), "new").unwrap();
        fs::write(work.path().join("secret.env"), "changed private").unwrap();
        let checkpoint = finish(before).unwrap();
        assert_eq!(checkpoint.changes.len(), 3);
        restore(data.path(), &session, &checkpoint.id).unwrap();
        assert_eq!(
            fs::read_to_string(work.path().join("中文.txt")).unwrap(),
            "before"
        );
        assert!(work.path().join("deleted.txt").exists());
        assert!(!work.path().join("new.txt").exists());
        assert_eq!(
            fs::read_to_string(work.path().join("unrelated.txt")).unwrap(),
            "other agent"
        );
        assert_eq!(
            fs::read_to_string(work.path().join("secret.env")).unwrap(),
            "changed private"
        );
    }
    #[test]
    fn apply_patch_tracks_every_file_including_move_destination() {
        let (work, data, session) = fixture();
        fs::write(work.path().join("edit.txt"), "one\n").unwrap();
        fs::write(work.path().join("del.txt"), "gone\n").unwrap();
        fs::write(work.path().join("move.txt"), "old\n").unwrap();
        assert!(Command::new("git")
            .arg("-C")
            .arg(work.path())
            .args(["add", "."])
            .status()
            .unwrap()
            .success());
        let mut before = capture(data.path(), &session, "message", work.path()).unwrap();
        let result = crate::tools::execute_tool(
            "ApplyPatch",
            serde_json::json!({"patch": "\
*** Begin Patch
*** Add File: added.txt
+new
*** Update File: edit.txt
@@
-one
+ONE
*** Delete File: del.txt
*** Update File: move.txt
*** Move to: moved.txt
@@
-old
+NEW
*** End Patch"}),
            work.path().to_str().unwrap(),
        )
        .unwrap();
        assert_eq!(result["success"], true, "{result}");
        before
            .record_result("ApplyPatch", &result.to_string(), false)
            .unwrap();
        let checkpoint = finish(before).unwrap();
        assert_eq!(checkpoint.changes.len(), 5);
        restore(data.path(), &session, &checkpoint.id).unwrap();
        assert!(!work.path().join("added.txt").exists());
        assert_eq!(
            fs::read_to_string(work.path().join("edit.txt")).unwrap(),
            "one\n"
        );
        assert_eq!(
            fs::read_to_string(work.path().join("del.txt")).unwrap(),
            "gone\n"
        );
        assert!(!work.path().join("moved.txt").exists());
        assert_eq!(
            fs::read_to_string(work.path().join("move.txt")).unwrap(),
            "old\n"
        );
    }

    #[test]
    fn refuses_external_edits_and_path_escape() {
        let (work, data, session) = fixture();
        fs::write(work.path().join("a"), "before").unwrap();
        let mut before = capture(data.path(), &session, "message", work.path()).unwrap();
        let hash = |s: &str| Some(crate::tools::file_change::digest(s.as_bytes()));
        crate::tools::file_change::Replaced::keep(b"before");
        before
            .record_path("a", hash("before"), hash("after"))
            .unwrap();
        assert!(before.record_path("../outside", None, None).is_err());
        fs::write(work.path().join("a"), "after").unwrap();
        let checkpoint = finish(before).unwrap();
        fs::write(work.path().join("a"), "user changed").unwrap();
        assert!(restore(data.path(), &session, &checkpoint.id).is_err());
        assert_eq!(
            fs::read_to_string(work.path().join("a")).unwrap(),
            "user changed"
        );
        assert!(scoped(work.path(), "../outside").is_err());
        assert!(scoped(work.path(), ".git/config").is_err());
        assert!(get(data.path(), &session, "../escape").is_err());
    }
    #[cfg(windows)]
    #[test]
    fn refuses_windows_junction_targets() {
        use std::os::windows::process::CommandExt;
        let (work, data, session) = fixture();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), "unchanged").unwrap();
        let junction = work.path().join("linked");
        let quote = |path: &Path| path.to_string_lossy().replace('\'', "''");
        let script = format!("$ErrorActionPreference='Stop'; $null=New-Item -ItemType Junction -Path '{}' -Target '{}'", quote(&junction), quote(outside.path()));
        assert!(Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(0x08000000)
            .status()
            .unwrap()
            .success());
        assert!(no_links(&junction.join("secret")).is_err());
        assert!(capture(data.path(), &session, "message", &junction).is_err());
        assert_eq!(
            fs::read_to_string(outside.path().join("secret")).unwrap(),
            "unchanged"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_alias_tests {
    use super::*;

    #[test]
    fn system_temp_alias_is_allowed_but_workspace_links_are_rejected() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        no_links(dir.path()).unwrap();
        let link = dir.path().join("linked");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        assert!(no_links(&link.join("file")).is_err());
    }
}
