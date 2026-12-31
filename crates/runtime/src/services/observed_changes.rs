//! What an ordinary foreground Bash command left changed in the project.
//!
//! A command such as `sed -i`, a heredoc or a formatter reports nothing about
//! the files it writes, so the model would need another call to look. Compare
//! the project before and after instead. This only observes: another process
//! may have written at the same time, so the result never claims ownership and
//! never feeds write receipts or permission checks. `/rewind` uses it only to
//! recognize a new version of a file the turn already edited.
//!
//! Everything runs in this process. iOS cannot start `git`, and a project need
//! not be a repository.
use crate::tools::{file_change, live_sqlite};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// The result field that carries the changes.
pub(crate) const FIELD: &str = "observed_file_changes";

const SCAN_TIMEOUT: Duration = Duration::from_millis(400);
const MAX_ENTRIES: usize = 30_000;
const MAX_FILE_BYTES: u64 = 256 * 1024;
/// Prior content is kept for files the command names, then for the most recently
/// modified ones. Other changed files are named without a diff.
const MAX_KEPT_BYTES: u64 = if cfg!(any(target_os = "ios", target_os = "android")) {
    2 * 1024 * 1024
} else {
    8 * 1024 * 1024
};
const MAX_KEPT_FILES: usize = 1000;
/// A file written this shortly before the scan can change again without a new
/// time stamp: Linux advances them in ticks of some milliseconds, FAT every 2 s.
const STAMP_GRAIN: Duration = Duration::from_secs(2);
const MAX_FILES: usize = 20;
/// Text of all diffs in one result.
const MAX_DIFF_BYTES: usize = 6000;

/// How long a project that was too large to scan in time is left alone.
const SLOW_PAUSE: Duration = Duration::from_secs(600);

fn slow() -> &'static Mutex<HashMap<PathBuf, Instant>> {
    static SLOW: OnceLock<Mutex<HashMap<PathBuf, Instant>>> = OnceLock::new();
    SLOW.get_or_init(Default::default)
}

fn is_slow(root: &Path) -> bool {
    let slow = slow().lock().unwrap_or_else(|e| e.into_inner());
    slow.get(root)
        .is_some_and(|since| since.elapsed() < SLOW_PAUSE)
}

#[derive(Clone, PartialEq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    /// Catches a write that keeps the length and restores the time.
    #[cfg(unix)]
    changed: (i64, i64, u64),
}

fn stamp(meta: &std::fs::Metadata) -> Stamp {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Stamp {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        changed: (meta.ctime(), meta.ctime_nsec(), meta.ino()),
    }
}

fn read(path: &Path) -> Option<Vec<u8>> {
    // Opening a database in use and closing it would release SQLite's locks.
    let meta = std::fs::symlink_metadata(path)
        .ok()
        .filter(|meta| meta.is_file())?;
    if meta.len() > MAX_FILE_BYTES || live_sqlite::in_use(path) {
        return None;
    }
    std::fs::read(path).ok()
}

struct Project {
    root: PathBuf,
    scanned: SystemTime,
    files: BTreeMap<PathBuf, Stamp>,
    kept: HashMap<PathBuf, Vec<u8>>,
}

pub(crate) struct Before(Vec<Project>);

/// One changed file, before it is reduced to what the model may see.
pub(crate) struct Change {
    pub path: PathBuf,
    pub before: Option<Vec<u8>>,
    pub after: Option<Vec<u8>>,
    kind: &'static str,
    /// The whole old and new content are known.
    comparable: bool,
}

impl Change {
    /// The model has seen the new version if it had the old one and gets this diff.
    pub fn updates_a_read(&self) -> bool {
        self.kind == "modified" && self.comparable
    }
}

/// Every file Git would not ignore, or None if there are too many.
fn scan(root: &Path) -> Option<BTreeMap<PathBuf, Stamp>> {
    let started = Instant::now();
    let mut files = BTreeMap::new();
    let walk = ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();
    for (count, entry) in walk.enumerate() {
        if count >= MAX_ENTRIES || started.elapsed() > SCAN_TIMEOUT {
            let mut slow = slow().lock().unwrap_or_else(|e| e.into_inner());
            slow.insert(root.to_owned(), Instant::now());
            return None;
        }
        let Ok(entry) = entry else { continue };
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            if let Ok(meta) = entry.metadata() {
                files.insert(entry.into_path(), stamp(&meta));
            }
        }
    }
    Some(files)
}

/// File names that appear as words in the commands.
fn named(commands: &[(&str, &Path)]) -> HashSet<OsString> {
    let split = |c: char| c.is_whitespace() || "'\"`=(){}[]<>|&;,:/\\".contains(c);
    let words = commands
        .iter()
        .flat_map(|(command, _)| command.split(split));
    words
        .filter(|word| !word.is_empty())
        .map(OsString::from)
        .collect()
}

fn keep(files: &BTreeMap<PathBuf, Stamp>, named: &HashSet<OsString>) -> HashMap<PathBuf, Vec<u8>> {
    let mut recent: Vec<_> = files
        .iter()
        .filter(|(_, stamp)| stamp.len <= MAX_FILE_BYTES)
        .collect();
    recent.sort_by_key(|(path, stamp)| {
        let named = path.file_name().is_some_and(|name| named.contains(name));
        std::cmp::Reverse((named, stamp.modified))
    });
    let mut room = MAX_KEPT_BYTES;
    let mut kept = HashMap::new();
    for (path, stamp) in recent.into_iter().take(MAX_KEPT_FILES) {
        if stamp.len > room {
            break;
        }
        if let Some(bytes) = read(path) {
            room = room.saturating_sub(bytes.len() as u64);
            kept.insert(path.clone(), bytes);
        }
    }
    kept
}

/// `cd DIR && ...` is how a model works in another checkout.
fn leading_directory(command: &str, cwd: &Path) -> Option<PathBuf> {
    let line = command
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with("set "))?;
    let rest = line.strip_prefix("cd ")?.trim_start();
    let end = rest.find(['&', ';', '|', '\n']).unwrap_or(rest.len());
    let word = rest[..end].trim();
    let quoted = ['"', '\'']
        .iter()
        .find_map(|q| word.strip_prefix(*q)?.strip_suffix(*q));
    let directory = quoted.unwrap_or(word);
    // Anything the shell would expand or split is not worth guessing.
    if directory.contains(['$', '`', '\\', '"', '\'', '*'])
        || (quoted.is_none() && directory.contains(char::is_whitespace))
    {
        return None;
    }
    let directory = match directory.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()?.join(rest),
        None => cwd.join(directory),
    };
    directory.is_dir().then_some(directory)
}

/// The repository around `directory`, or the directory itself without one.
fn project(directory: &Path) -> Option<PathBuf> {
    let directory = directory.canonicalize().ok()?;
    let root = directory.ancestors().find(|dir| dir.join(".git").exists());
    Some(root.unwrap_or(&directory).to_owned())
}

/// Record the state a foreground command starts from.
pub(crate) async fn before(commands: &[(&str, &Path)]) -> Before {
    let mut roots = BTreeSet::new();
    for (command, cwd) in commands {
        if crate::permissions::shell_read_only::is_read_only(command) {
            continue;
        }
        roots.extend(project(cwd));
        roots.extend(leading_directory(command, cwd).as_deref().and_then(project));
    }
    // A folder inside another one is scanned with it.
    let outer = roots.clone();
    roots.retain(|root| {
        !outer
            .iter()
            .any(|other| other != root && root.starts_with(other))
    });
    let named = named(commands);
    let scanned = tokio::task::spawn_blocking(move || {
        roots
            .into_iter()
            .filter(|root| !is_slow(root))
            .filter_map(|root| {
                let scanned = SystemTime::now();
                let files = scan(&root)?;
                let kept = keep(&files, &named);
                Some(Project {
                    root,
                    scanned,
                    files,
                    kept,
                })
            })
            .collect()
    });
    Before(scanned.await.unwrap_or_default())
}

impl Before {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The files that changed since, and how many more were left out.
    pub(crate) async fn changes(self) -> (Vec<Change>, usize) {
        let compared = tokio::task::spawn_blocking(move || {
            let mut changes = Vec::new();
            let mut omitted = 0;
            for project in self.0 {
                project.compare(&mut changes, &mut omitted);
            }
            (changes, omitted)
        });
        compared.await.unwrap_or_default()
    }
}

impl Project {
    fn compare(mut self, changes: &mut Vec<Change>, omitted: &mut usize) {
        let Some(now) = scan(&self.root) else { return };
        let gone = self.files.keys().filter(|path| !now.contains_key(*path));
        let written = now
            .iter()
            .filter(|(path, stamp)| self.files.get(*path) != Some(*stamp));
        let mut paths: BTreeSet<_> = gone.chain(written.map(|(path, _)| path)).cloned().collect();
        // Their equal stamps prove nothing, so compare the content.
        let recent = self.scanned.checked_sub(STAMP_GRAIN);
        for (path, bytes) in &self.kept {
            let fresh = self
                .files
                .get(path)
                .is_some_and(|stamp| stamp.modified >= recent);
            if fresh && !paths.contains(path) && read(path).is_some_and(|now| now != *bytes) {
                paths.insert(path.clone());
            }
        }
        for path in paths {
            if changes.len() == MAX_FILES {
                *omitted += 1;
                continue;
            }
            let exists = now.contains_key(&path);
            // A new ignore rule hides a file without deleting it.
            if !exists && path.symlink_metadata().is_ok() {
                continue;
            }
            let existed = self.files.contains_key(&path);
            let kind = match (existed, exists) {
                (false, _) => "created",
                (true, false) => "deleted",
                (true, true) => "modified",
            };
            let before = self.kept.remove(&path);
            let after = exists.then(|| read(&path)).flatten();
            // Touched, or rewritten with the same bytes.
            if kind == "modified" && after.is_some() && after == before {
                continue;
            }
            let text = |bytes: &Option<Vec<u8>>| {
                bytes
                    .as_ref()
                    .is_some_and(|bytes| !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok())
            };
            let comparable = (!existed || text(&before)) && (!exists || text(&after));
            changes.push(Change {
                path,
                before,
                after,
                kind,
                comparable,
            });
        }
    }
}

/// The result field for `changes`. `readable` decides whether file text may be
/// shown; `shown` gets each change whose whole diff is in the result.
pub(crate) fn report(
    changes: &[Change],
    omitted: usize,
    workspace: &Path,
    readable: impl Fn(&Path) -> bool,
    mut shown: impl FnMut(&Change),
) -> Option<Value> {
    if changes.is_empty() {
        return None;
    }
    let mut room = MAX_DIFF_BYTES;
    let files: Vec<Value> = changes
        .iter()
        .map(|change| {
            let name = change.path.strip_prefix(workspace).unwrap_or(&change.path);
            let mut entry =
                json!({"path":dunce::simplified(name).to_string_lossy(),"kind":change.kind});
            if !change.comparable || !readable(&change.path) {
                return entry;
            }
            if change.kind != "created" {
                let digest = |bytes: &Option<Vec<u8>>| bytes.as_deref().map(file_change::digest);
                entry["baseline"] =
                    json!({"before":digest(&change.before),"after":digest(&change.after)});
            }
            let text =
                |bytes: &Option<Vec<u8>>| String::from_utf8(bytes.clone().unwrap_or_default()).ok();
            let mut diff = file_change::completed_text(
                &change.path,
                text(&change.before),
                text(&change.after),
            );
            for key in ["added", "removed"] {
                if !diff[key].is_null() {
                    entry[key] = diff[key].take();
                }
            }
            // The command holds a new file's text, and a deleted one is gone.
            if change.kind != "modified" || diff["rows"].is_null() {
                return entry;
            }
            let size = diff["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| row["text"].as_str().map_or(0, str::len) + 2)
                .sum::<usize>();
            if diff["truncated"] == true || size > room {
                entry["diff_omitted"] = json!(true);
                return entry;
            }
            room -= size;
            entry["rows"] = diff["rows"].take();
            // The command may not have touched this file at all, so its secrets
            // must not reach the model just because it changed meanwhile.
            let masked = mask_rows(&change.path, &mut entry["rows"]);
            if diff["format_notes"]
                .as_array()
                .is_some_and(|notes| !notes.is_empty())
            {
                entry["format_notes"] = diff["format_notes"].take();
            }
            // A masked diff does not show the file as it is.
            if !masked {
                shown(change);
            }
            entry
        })
        .collect();
    let mut value = json!({"files":files});
    if omitted > 0 {
        value["omitted"] = json!(omitted);
    }
    Some(value)
}

fn mask_rows(path: &Path, rows: &mut Value) -> bool {
    let data = path.extension().is_none_or(|extension| {
        ["yaml", "yml", "json", "jsonc", "toml", "ini", "conf", "cfg", "env", "properties", "log", "txt"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    });
    let mut masked = false;
    for row in rows.as_array_mut().into_iter().flatten() {
        let Some(text) = row["text"].as_str() else {
            continue;
        };
        if let Some(text) = crate::services::compaction::credentials::mask_file_values(text, !data) {
            row["text"] = json!(text);
            masked = true;
        }
    }
    masked
}

/// `src/a.rs (+2 -1)` for each file, then how many are missing.
pub fn summary(value: &Value) -> Vec<String> {
    let mut lines: Vec<_> = value["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| {
            let mut line = file["path"].as_str()?.to_owned();
            let kind = file["kind"].as_str().unwrap_or("modified");
            let mut notes = Vec::new();
            if kind != "modified" {
                notes.push(kind.to_owned());
            }
            if let Some((added, removed)) = file["added"].as_u64().zip(file["removed"].as_u64()) {
                notes.push(match kind {
                    "created" => format!("+{added}"),
                    "deleted" => format!("-{removed}"),
                    _ => format!("+{added} -{removed}"),
                });
            }
            if !notes.is_empty() {
                line.push_str(&format!(" ({})", notes.join(", ")));
            }
            Some(line)
        })
        .collect();
    if let Some(omitted) = value["omitted"].as_u64() {
        lines.push(format!("{omitted} more files"));
    }
    lines
}

/// The text the model reads after the command's own output.
pub(crate) fn model_text(value: &Value) -> Option<String> {
    let files = value["files"]
        .as_array()
        .filter(|files| !files.is_empty())?;
    let mut lines =
        vec!["Files changed while this command ran, by it or by another process:".to_owned()];
    for (summary, file) in summary(value)
        .into_iter()
        .zip(files.iter().map(Some).chain([None]))
    {
        let Some(file) = file else {
            lines.push(summary);
            break;
        };
        let omitted = if file["diff_omitted"] == true {
            "; diff too long, not shown"
        } else {
            ""
        };
        lines.push(format!("{summary}{omitted}"));
        for note in file["format_notes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            lines.push(format!("  ({note})"));
        }
        let mut next = None;
        for row in file["rows"].as_array().into_iter().flatten() {
            let (old, new) = (row["old_line"].as_u64(), row["new_line"].as_u64());
            // Rows are contiguous within a hunk; a jump starts the next one.
            let follows =
                next.is_some_and(|(o, n)| old.is_none_or(|l| l == o) && new.is_none_or(|l| l == n));
            if !follows {
                let at = new.or(old).unwrap_or(1);
                lines.push(format!("@@ line {at} @@"));
                next = Some((old.or(new).unwrap_or(at), at));
            }
            let mark = match row["kind"].as_str() {
                Some("added") => '+',
                Some("removed") => '-',
                _ => ' ',
            };
            lines.push(format!(
                "{mark}{}",
                row["text"].as_str().unwrap_or_default()
            ));
            if let Some((o, n)) = &mut next {
                if let Some(old) = old {
                    *o = old + 1;
                }
                if let Some(new) = new {
                    *n = new + 1;
                }
            }
        }
    }
    Some(lines.join("\n"))
}

#[cfg(test)]
#[path = "observed_changes_tests.rs"]
mod tests;
