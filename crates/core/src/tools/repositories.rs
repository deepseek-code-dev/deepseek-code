//! The Git repositories on this machine (`<data_dir>/data/repositories.sqlite`), so a
//! session uses a checkout that is already here instead of cloning it again.
//!
//! Only paths and remote addresses are kept. They come from the folders sessions
//! worked in and a bounded scan around them, and each is read again from disk
//! before it is shown, so a moved or deleted checkout never appears.

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

pub(crate) const COMMAND: &str = "dc-repos";
pub(crate) const USAGE: &str = "Usage: dc-repos [TEXT] [--json]\n\nList the Git repositories on this machine whose path or remote contains TEXT,\nwhich may also be a clone URL. Prints each path with its branch and remotes.";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS deepseek_code_repositories (
    path TEXT PRIMARY KEY,
    remotes TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_repository_folders (
    path TEXT PRIMARY KEY,
    included INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS deepseek_code_repository_scan (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    finished_at INTEGER NOT NULL
);";

/// Scan again after this long.
const RESCAN: Duration = Duration::from_secs(6 * 60 * 60);
const BACKGROUND_BUDGET: Duration = Duration::from_secs(20);
const LOOKUP_BUDGET: Duration = Duration::from_secs(5);
const MAX_LISTED: usize = 100;

/// Folders that never hold a checkout of interest, or hold very many files.
const SKIPPED: [&str; 12] = [
    "node_modules", "target", "vendor", "dist", "build", "venv", "__pycache__", "site-packages",
    "Library", "AppData", "snap", "lost+found",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    pub path: PathBuf,
    /// The branch, or the short commit of a detached checkout.
    pub branch: String,
    /// Name and address, without credentials.
    pub remotes: Vec<(String, String)>,
    /// The repository a linked worktree belongs to.
    pub worktree_of: Option<PathBuf>,
}

impl Repository {
    /// Reads `dir/.git` directly: starting Git for each folder would be slow.
    fn read(dir: &Path) -> Option<Self> {
        let dot_git = dir.join(".git");
        let git_dir = if dot_git.is_dir() {
            dot_git
        } else {
            let text = std::fs::read_to_string(&dot_git).ok()?;
            dir.join(text.strip_prefix("gitdir:")?.trim())
        };
        // A submodule belongs to the repository around it.
        let parts: Vec<_> = git_dir.components().map(|part| part.as_os_str()).collect();
        if parts.windows(2).any(|pair| pair[0] == ".git" && pair[1] == "modules") {
            return None;
        }
        let common = std::fs::read_to_string(git_dir.join("commondir"))
            .map(|text| git_dir.join(text.trim()))
            .ok();
        let config = std::fs::read_to_string(common.as_ref().unwrap_or(&git_dir).join("config")).ok()?;
        let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
        let head = head.trim();
        let branch = match head.strip_prefix("ref: refs/heads/") {
            Some(branch) => branch.to_owned(),
            None => format!("detached at {}", head.get(..8).unwrap_or(head)),
        };
        Some(Self {
            path: dir.to_owned(),
            branch,
            remotes: remotes(&config),
            worktree_of: common
                .and_then(|common| common.canonicalize().ok())
                .and_then(|common| common.parent().map(Path::to_owned)),
        })
    }

    fn has_remote(&self, key: &str) -> bool {
        self.remotes
            .iter()
            .any(|(_, url)| remote_key(url).as_deref() == Some(key))
    }

    fn json(&self) -> Value {
        json!({
            "path": self.path,
            "branch": self.branch,
            "remotes": self.remotes.iter().cloned().collect::<BTreeMap<_, _>>(),
            "worktree_of": self.worktree_of,
        })
    }
}

fn remotes(config: &str) -> Vec<(String, String)> {
    let mut remotes: Vec<(String, String)> = Vec::new();
    let mut section: Option<String> = None;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line
                .strip_prefix("[remote \"")
                .and_then(|rest| rest.strip_suffix("\"]"))
                .map(str::to_owned);
        } else if let (Some(name), Some((key, url))) = (&section, line.split_once('=')) {
            if key.trim() == "url" && !remotes.iter().any(|(known, _)| known == name) {
                remotes.push((name.clone(), without_credentials(url.trim().trim_matches('"'))));
            }
        }
    }
    remotes
}

/// Remote addresses may hold a token as user name, password or query.
fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let authority = match authority.rsplit_once('@') {
        Some((user, host)) if scheme == "ssh" => {
            format!("{}@{host}", user.split(':').next().unwrap_or_default())
        }
        Some((_, host)) => host.to_owned(),
        None => authority.to_owned(),
    };
    format!("{scheme}://{authority}/{path}")
}

/// `host/owner/name`, equal for the SSH and HTTPS addresses of one repository.
/// `None` for a local path or an address the shell still has to expand.
pub(crate) fn remote_key(url: &str) -> Option<String> {
    let url = url.trim();
    if url.contains(['$', '`']) {
        return None;
    }
    let (host, path) = match url.split_once("://") {
        Some(("file", _)) => return None,
        Some((_, rest)) => {
            let (authority, path) = rest.split_once('/')?;
            let host = authority.rsplit('@').next()?;
            (host.split(':').next()?, path)
        }
        None => {
            let (host, path) = url.split_once(':')?;
            // `C:\code` is a drive, `./a:b` a path.
            if host.len() < 2 || host.contains(['/', '\\']) {
                return None;
            }
            (host.rsplit('@').next()?, path)
        }
    };
    let path = path.split(['?', '#']).next()?.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let host = if host == "ssh.github.com" { "github.com" } else { host };
    (!host.is_empty() && !path.is_empty()).then(|| format!("{host}/{path}").to_lowercase())
}

fn database(data_dir: &Path) -> PathBuf {
    data_dir.join("data").join("repositories.sqlite")
}

fn open(data_dir: &Path) -> Result<Connection> {
    let path = database(data_dir);
    std::fs::create_dir_all(path.parent().context("Invalid data directory")?)?;
    let conn = Connection::open(&path)
        .with_context(|| format!("Opening the repository index {}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

fn save(conn: &mut Connection, found: &[Repository]) -> Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for repository in found {
        tx.execute(
            "INSERT INTO deepseek_code_repositories(path, remotes) VALUES(?1, ?2)
             ON CONFLICT(path) DO UPDATE SET remotes = excluded.remotes",
            params![
                repository.path.to_string_lossy(),
                serde_json::to_string(&repository.remotes)?
            ],
        )?;
    }
    Ok(tx.commit()?)
}

/// The folders the user added (`true`) or ignored (`false`).
pub fn folders(data_dir: &Path) -> Result<Vec<(PathBuf, bool)>> {
    if !database(data_dir).exists() {
        return Ok(Vec::new());
    }
    listed_folders(&open(data_dir)?)
}

fn listed_folders(conn: &Connection) -> Result<Vec<(PathBuf, bool)>> {
    let mut stmt = conn
        .prepare("SELECT path, included FROM deepseek_code_repository_folders ORDER BY path")?;
    let rows = stmt.query_map([], |row| {
        Ok((PathBuf::from(row.get::<_, String>(0)?), row.get(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Adds a folder to scan (`Some(true)`), ignores it (`Some(false)`), or forgets
/// what was chosen for it (`None`).
pub fn choose_folder(data_dir: &Path, folder: &Path, included: Option<bool>) -> Result<()> {
    let conn = open(data_dir)?;
    let path = folder.to_string_lossy();
    match included {
        Some(included) => conn.execute(
            "INSERT INTO deepseek_code_repository_folders(path, included) VALUES(?1, ?2)
             ON CONFLICT(path) DO UPDATE SET included = excluded.included",
            params![path, included],
        )?,
        None => conn.execute(
            "DELETE FROM deepseek_code_repository_folders WHERE path = ?1",
            [path],
        )?,
    };
    Ok(())
}

fn ignored(folders: &[(PathBuf, bool)], path: &Path) -> bool {
    folders
        .iter()
        .filter(|(folder, _)| path.starts_with(folder))
        .max_by_key(|(folder, _)| folder.components().count())
        .is_some_and(|(_, included)| !included)
}

/// Every indexed repository that `wanted` accepts by its stored path and remotes,
/// read again from disk. Those that are gone are removed.
fn stored(
    data_dir: &Path,
    wanted: impl Fn(&str, &[(String, String)]) -> bool,
) -> Result<Vec<Repository>> {
    if !database(data_dir).exists() {
        return Ok(Vec::new());
    }
    let conn = open(data_dir)?;
    let folders = listed_folders(&conn)?;
    let rows: Vec<(String, String)> = conn
        .prepare("SELECT path, remotes FROM deepseek_code_repositories ORDER BY path")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut found = Vec::new();
    for (path, remotes) in rows {
        let remotes: Vec<(String, String)> = serde_json::from_str(&remotes).unwrap_or_default();
        if !wanted(&path, &remotes) || ignored(&folders, Path::new(&path)) {
            continue;
        }
        match Repository::read(Path::new(&path)) {
            Some(repository) => found.push(repository),
            None => {
                // A sandboxed shell may not write here; the entry is skipped anyway.
                let _ = conn.execute(
                    "DELETE FROM deepseek_code_repositories WHERE path = ?1",
                    [&path],
                );
            }
        }
    }
    // A repository comes before its worktrees.
    found.sort_by_key(|repository| repository.worktree_of.is_some());
    Ok(found)
}

/// Repositories whose path or remote contains `text`; all of them without it.
pub fn search(data_dir: &Path, text: &str) -> Result<Vec<Repository>> {
    let text = text.trim().to_lowercase();
    let key = remote_key(&text);
    stored(data_dir, |path, remotes| {
        path.to_lowercase().contains(&text)
            || remotes.iter().any(|(_, url)| {
                url.to_lowercase().contains(&text) || (key.is_some() && remote_key(url) == key)
            })
    })
}

/// Records the repository `dir` is in.
pub(crate) fn observe(data_dir: &Path, dir: &Path) {
    static SEEN: Mutex<BTreeSet<(PathBuf, PathBuf)>> = Mutex::new(BTreeSet::new());
    let Some(top) = dir.ancestors().find(|dir| dir.join(".git").exists()) else {
        return;
    };
    let entry = (data_dir.to_owned(), top.to_owned());
    if temporary(top) || SEEN.lock().is_ok_and(|seen| seen.contains(&entry)) {
        return;
    }
    let Some(repository) = Repository::read(top) else {
        return;
    };
    match open(data_dir).and_then(|mut conn| save(&mut conn, &[repository])) {
        Ok(()) => {
            if let Ok(mut seen) = SEEN.lock() {
                seen.insert(entry);
            }
        }
        Err(error) => tracing::debug!(%error, "Could not record a repository"),
    }
}

/// Throwaway checkouts, such as those of tests, are not worth remembering.
fn temporary(path: &Path) -> bool {
    path.starts_with(std::env::temp_dir())
}

/// Scans in the background when the last scan is old. A throwaway data directory
/// belongs to a test, which must not walk the user's home folder.
pub(crate) fn refresh_in_background(data_dir: &Path) {
    static RUNNING: Mutex<()> = Mutex::new(());
    static CHECKED: Mutex<Option<Instant>> = Mutex::new(None);
    if cfg!(test) || temporary(data_dir) {
        return;
    }
    if let Ok(mut checked) = CHECKED.lock() {
        if checked.is_some_and(|at| at.elapsed() < Duration::from_secs(60 * 60)) {
            return;
        }
        *checked = Some(Instant::now());
    }
    let data_dir = data_dir.to_owned();
    let start = std::thread::Builder::new().name("repositories".into());
    let _ = start.spawn(move || {
        let Ok(_running) = RUNNING.try_lock() else {
            return;
        };
        match scan_age(&data_dir) {
            Ok(Some(age)) if age < RESCAN => {}
            _ => {
                if let Err(error) = scan(&data_dir, &default_roots(&data_dir), BACKGROUND_BUDGET) {
                    tracing::debug!(%error, "Could not scan for repositories");
                }
            }
        }
    });
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as i64)
}

fn scan_age(data_dir: &Path) -> Result<Option<Duration>> {
    use rusqlite::OptionalExtension;
    let finished: Option<i64> = open(data_dir)?
        .query_row(
            "SELECT finished_at FROM deepseek_code_repository_scan WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    Ok(finished.map(|at| Duration::from_secs(now().saturating_sub(at).max(0) as u64)))
}

/// Where to look, with how many levels below: the user's folders, those around
/// the folders of earlier sessions, the home folder and the usual shared ones.
fn default_roots(data_dir: &Path) -> Vec<(PathBuf, usize)> {
    let mut roots: Vec<(PathBuf, usize)> = folders(data_dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, included)| *included)
        .map(|(folder, _)| (folder, 6))
        .collect();
    let mut used = session_folders(data_dir).unwrap_or_default();
    used.extend(
        stored(data_dir, |_, _| true)
            .unwrap_or_default()
            .into_iter()
            .map(|repository| repository.path),
    );
    for folder in used {
        // The folders beside a checkout usually hold its sibling projects.
        let top = folder
            .ancestors()
            .find(|dir| dir.join(".git").exists())
            .unwrap_or(&folder);
        if let Some(parent) = top.parent().filter(|dir| dir.components().count() > 2) {
            roots.push((parent.to_owned(), 2));
        }
    }
    roots.extend(dirs::home_dir().map(|home| (home, 5)));
    if cfg!(unix) {
        roots.extend(["/srv", "/workspace", "/workspaces"].map(|dir| (dir.into(), 5)));
    }
    roots
}

fn session_folders(data_dir: &Path) -> Result<Vec<PathBuf>> {
    let path = data_dir.join("global.db");
    let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = conn.prepare(
        "SELECT DISTINCT workspace_path FROM deepseek_code_conversations
         WHERE workspace_path IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |row| Ok(PathBuf::from(row.get::<_, String>(0)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Scans now. Returns how many repositories it saw.
pub fn rescan(data_dir: &Path) -> Result<usize> {
    scan(data_dir, &default_roots(data_dir), BACKGROUND_BUDGET)
}

/// Breadth first, so a limit on time drops only the deepest folders.
fn scan(data_dir: &Path, roots: &[(PathBuf, usize)], budget: Duration) -> Result<usize> {
    let deadline = Instant::now() + budget;
    let mut conn = open(data_dir)?;
    let folders = listed_folders(&conn)?;
    let mut queue: VecDeque<(PathBuf, usize)> = roots.iter().cloned().collect();
    let mut seen: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let (mut batch, mut count) = (Vec::new(), 0);
    while let Some((dir, levels)) = queue.pop_front() {
        if Instant::now() > deadline {
            break;
        }
        // Reached again with more levels to go, a folder is worth a second look.
        if seen.get(&dir).is_some_and(|known| *known >= levels) || ignored(&folders, &dir) {
            continue;
        }
        let first = seen.insert(dir.clone(), levels).is_none();
        if dir.join(".git").exists() {
            if let Some(repository) = Repository::read(&dir).filter(|_| first) {
                batch.push(repository);
                count += 1;
            }
        }
        if batch.len() >= 20 {
            save(&mut conn, &std::mem::take(&mut batch))?;
        }
        if levels == 0 {
            continue;
        }
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            // Not through links: they could lead anywhere, even back up.
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with('.') && !SKIPPED.contains(&name.as_ref()) {
                queue.push_back((entry.path(), levels - 1));
            }
        }
    }
    save(&mut conn, &batch)?;
    conn.execute(
        "INSERT INTO deepseek_code_repository_scan(id, finished_at) VALUES(1, ?1)
         ON CONFLICT(id) DO UPDATE SET finished_at = excluded.finished_at",
        [now()],
    )?;
    Ok(count)
}

pub fn render(repositories: &[Repository]) -> String {
    let mut text = String::new();
    for repository in repositories.iter().take(MAX_LISTED) {
        text.push_str(&format!("{}  [{}]", repository.path.display(), repository.branch));
        if let Some(main) = &repository.worktree_of {
            text.push_str(&format!("  worktree of {}", main.display()));
        }
        text.push('\n');
        // A worktree has the remotes of its repository.
        for (name, url) in repository
            .remotes
            .iter()
            .filter(|_| repository.worktree_of.is_none())
        {
            text.push_str(&format!("  {name}  {url}\n"));
        }
    }
    if let Some(more) = repositories.len().checked_sub(MAX_LISTED + 1) {
        text.push_str(&format!("{} more; add text to narrow the list\n", more + 1));
    }
    text
}

pub(crate) fn enabled(data_dir: &Path) -> bool {
    crate::services::session_messages::context(data_dir)
        .and_then(|context| crate::services::memory_files::config(&context))
        .map_or(true, |config| config.repositories_enabled)
}

/// Runs `dc-repos`: standard output, standard error and the exit code.
pub(crate) fn run(args: &[String]) -> (String, String, i32) {
    if args.iter().any(|arg| matches!(arg.as_str(), "-h" | "--help")) {
        return (format!("{USAGE}\n"), String::new(), 0);
    }
    match run_search(args) {
        Ok(found) if !found.is_empty() => (found, String::new(), 0),
        Ok(_) => (
            String::new(),
            "dc-repos: no matching repository on this machine\n".into(),
            1,
        ),
        Err(error) => (String::new(), format!("{COMMAND}: {error:#}\n"), 2),
    }
}

fn run_search(args: &[String]) -> Result<String> {
    let mut text = Vec::new();
    let mut as_json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => as_json = true,
            flag if flag.starts_with('-') => bail!("unknown argument: {flag}\n{USAGE}"),
            word => text.push(word),
        }
    }
    let data_dir = match super::brush_todo::current() {
        Some(context) => context.root,
        None => crate::runtime::resolve_default_data_dir()?,
    };
    if !enabled(&data_dir) {
        bail!("the repository index is turned off in /config");
    }
    let text = text.join(" ");
    let mut found = search(&data_dir, &text)?;
    if found.is_empty() {
        // It may be new, or the first scan has not finished.
        scan(&data_dir, &default_roots(&data_dir), LOOKUP_BUDGET)?;
        found = search(&data_dir, &text)?;
    }
    Ok(match (found.is_empty(), as_json) {
        (true, _) => String::new(),
        (false, true) => format!("{}\n", found.iter().map(Repository::json).collect::<Value>()),
        (false, false) => render(&found),
    })
}

/// Answers a `git clone` of something this machine already has, once for each
/// repository and session. `None` lets the command run.
pub(crate) fn clone_notice(command: &str, cwd: &Path) -> Option<String> {
    let clones = clones(command);
    if clones.is_empty() || temporary(cwd) {
        return None;
    }
    let (data_dir, session) = super::background_shell::owner()?;
    notice(&data_dir, &session, &clones)
}

fn notice(data_dir: &Path, session: &str, clones: &[Clone]) -> Option<String> {
    static TOLD: Mutex<Option<HashSet<(String, String)>>> = Mutex::new(None);
    let mut listed = String::new();
    for clone in clones {
        let Some(key) = remote_key(&clone.url) else {
            continue;
        };
        if clone.target.as_deref().is_some_and(|to| temporary(Path::new(to))) {
            continue;
        }
        let told = (session.to_owned(), key.clone());
        let mut seen = TOLD.lock().ok()?;
        if seen.get_or_insert_default().contains(&told) || !enabled(data_dir) {
            continue;
        }
        let found = stored(data_dir, |_, remotes| {
            remotes
                .iter()
                .any(|(_, url)| remote_key(url).as_deref() == Some(&key))
        })
        .unwrap_or_default();
        let found: Vec<_> = found.into_iter().filter(|one| one.has_remote(&key)).collect();
        if !found.is_empty() {
            seen.get_or_insert_default().insert(told);
            listed.push_str(&render(&found));
        }
    }
    (!listed.is_empty()).then(|| {
        format!(
            "Nothing was run: this machine already has what the command would clone.\n{listed}Use that checkout. Before pulling or switching branches there, check `git status` and keep uncommitted work. If the user asked for a new copy, or you need a separate one, run the same command again and it will proceed."
        )
    })
}

/// Records the repository a command ended in and those it cloned.
pub(crate) fn after_command(data_dir: &Path, command: &str, cwd: &Path) {
    observe(data_dir, cwd);
    for dir in visited(command, cwd) {
        observe(data_dir, &dir);
    }
    observe_clones(data_dir, command, cwd);
    refresh_in_background(data_dir);
}

/// The folders a script names in `cd DIR` and `git -C DIR`.
fn visited(command: &str, cwd: &Path) -> Vec<PathBuf> {
    simple_commands(command)
        .iter()
        .filter_map(|words| {
            let dir = match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["cd", dir, ..] | ["git", "-C", dir, ..] => dir,
                _ => return None,
            };
            absolute(dir, cwd).ok().filter(|dir| dir.is_dir())
        })
        .collect()
}

fn observe_clones(data_dir: &Path, command: &str, cwd: &Path) {
    for clone in clones(command) {
        let name = clone.target.clone().or_else(|| {
            let key = remote_key(&clone.url)?;
            let name = clone.url.trim_end_matches('/');
            let name = name.strip_suffix(".git").unwrap_or(name);
            let from = name.len().checked_sub(key.rsplit('/').next()?.len())?;
            name.get(from..).map(str::to_owned)
        });
        if let Some(path) = name.map(|name| cwd.join(name)) {
            if path.join(".git").exists() {
                observe(data_dir, &path);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Clone {
    url: String,
    target: Option<String>,
}

/// The `git clone` and `gh repo clone` commands of a script. Text in quotes, a
/// here-document, or another command's arguments is not one.
fn clones(command: &str) -> Vec<Clone> {
    if !command.contains("clone") {
        return Vec::new();
    }
    simple_commands(command)
        .iter()
        .filter_map(|words| clone_of(words))
        .collect()
}

fn clone_of(words: &[String]) -> Option<Clone> {
    let mut words = words.iter().map(String::as_str).skip_while(|word| {
        matches!(*word, "sudo" | "env" | "time" | "command" | "exec" | "then" | "do" | "else" | "if" | "!" | "{" | "(")
            || word
                .split_once('=')
                .is_some_and(|(name, _)| !name.is_empty() && !name.contains(['/', '-', ':']))
    });
    let github = match words.next()? {
        "git" => false,
        "gh" if words.next()? == "repo" => true,
        _ => return None,
    };
    loop {
        match words.next()? {
            "clone" => break,
            "-C" | "-c" if !github => {
                words.next()?;
            }
            flag if flag.starts_with('-') && !github => {}
            _ => return None,
        }
    }
    let mut plain = Vec::new();
    while let Some(word) = words.next() {
        match word {
            "--" if github => break,
            "-b" | "--branch" | "--depth" | "-o" | "--origin" | "--reference" | "--filter" | "-j"
            | "--jobs" | "-c" | "--config" | "-u" | "--upload-pack" | "--template"
            | "--separate-git-dir" | "--shallow-since" | "--shallow-exclude"
            | "--server-option" | "--bundle-uri" | "--reference-if-able" => {
                words.next();
            }
            // A redirection, with its file as part of it or as the next word.
            word if word.ends_with(['>', '<']) => {
                words.next();
            }
            word if word.starts_with('-') || word.contains(['>', '<']) => {}
            word => plain.push(word.to_owned()),
        }
    }
    let mut plain = plain.into_iter();
    let mut url = plain.next()?;
    if github && !url.contains(':') {
        url = format!("https://github.com/{url}");
    }
    Some(Clone {
        url,
        target: plain.next(),
    })
}

/// Splits a script into commands of plain words. It stops at a here-document.
fn simple_commands(script: &str) -> Vec<Vec<String>> {
    let mut commands = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = script.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(open) = quote {
            if ch == open {
                quote = None;
            } else {
                word.get_or_insert_default().push(ch);
            }
            continue;
        }
        let end = match ch {
            '\'' | '"' => {
                quote = Some(ch);
                word.get_or_insert_default();
                continue;
            }
            // A line that goes on, or an escaped character.
            '\\' if chars.peek() == Some(&'\n') => {
                chars.next();
                false
            }
            '<' if chars.peek() == Some(&'<') => break,
            ';' | '&' | '|' | '\n' => {
                // `2>&1` is a redirection, not the end of the command.
                if ch == '&' && word.as_deref().is_some_and(|word| word.ends_with('>')) {
                    word.get_or_insert_default().push(ch);
                    continue;
                }
                true
            }
            '(' | ')' if word.as_deref().is_none_or(|word| !word.ends_with('$')) => true,
            ch if ch.is_whitespace() => false,
            ch => {
                word.get_or_insert_default().push(ch);
                continue;
            }
        };
        let last = commands.last_mut().expect("one command is always open");
        last.extend(word.take());
        if end && !last.is_empty() {
            commands.push(Vec::new());
        }
    }
    if let Some(last) = commands.last_mut() {
        last.extend(word);
    }
    commands
}

/// An absolute path without `.` and `..`, for a folder the user names.
pub fn absolute(folder: &str, cwd: &Path) -> Result<PathBuf> {
    let folder = folder.trim();
    let path = match folder.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().context("No home folder")?.join(rest),
        None if folder == "~" => dirs::home_dir().context("No home folder")?,
        None => cwd.join(folder),
    };
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            part => clean.push(part),
        }
    }
    Ok(clean)
}

#[cfg(test)]
#[path = "repositories_tests.rs"]
mod tests;
