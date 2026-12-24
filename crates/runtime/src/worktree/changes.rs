use super::session::{command, git};
use anyhow::{ensure, Context, Result};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

fn git_raw(cwd: &Path, args: &[&str]) -> Result<String> {
    let output = command(cwd, args)?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[derive(Clone, Serialize)]
pub struct ChangedFile {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    pub binary: bool,
    pub status: String,
}

#[derive(Serialize)]
pub struct RepositoryChanges {
    pub workspace_path: String,
    pub is_repository: bool,
    pub branch: Option<String>,
    pub github_url: Option<String>,
    pub compare_url: Option<String>,
    pub added: usize,
    pub removed: usize,
    pub files: Vec<ChangedFile>,
}

fn baseline(cwd: &Path) -> Result<(String, &'static str)> {
    let head = command(cwd, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    if head.status.success() {
        return Ok((String::from_utf8_lossy(&head.stdout).trim().into(), "head"));
    }
    let branch = git(cwd, &["symbolic-ref", "HEAD"])?;
    let exists = command(cwd, &["show-ref", "--verify", "--quiet", &branch])?;
    ensure!(
        exists.status.code() == Some(1),
        "Cannot resolve repository HEAD"
    );
    Ok((
        git(cwd, &["hash-object", "-t", "tree", "--stdin"])?,
        "empty-tree",
    ))
}

fn base(cwd: &Path) -> Result<String> {
    Ok(baseline(cwd)?.0)
}

fn root(cwd: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(cwd, &["rev-parse", "--show-toplevel"])?))
}

fn untracked_stats(path: &Path) -> Result<(usize, bool)> {
    use std::io::Read;
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || metadata.is_dir() {
        return Ok((0, true));
    }
    let mut file = std::fs::File::open(path)?;
    let mut buffer = [0u8; 65536];
    let mut lines = 0;
    let mut last = None;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        if buffer[..count].contains(&0) {
            return Ok((0, true));
        }
        lines += buffer[..count]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count();
        last = Some(buffer[count - 1]);
    }
    Ok((
        lines + usize::from(last.is_some() && last != Some(b'\n')),
        false,
    ))
}

fn github_url(remote: &str) -> Option<String> {
    let path = remote
        .strip_prefix("git@github.com:")
        .or_else(|| remote.strip_prefix("https://github.com/"))
        .or_else(|| remote.strip_prefix("ssh://git@github.com/"))?;
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|p| {
            p.is_empty()
                || *p == "."
                || *p == ".."
                || !p
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
    {
        return None;
    }
    Some(format!("https://github.com/{path}"))
}

/// Root and comparison base of the work tree, or `None` outside a repository.
fn work_tree(cwd: &Path) -> Result<Option<(PathBuf, String)>> {
    crate::subprocess::check()?;
    let probe = command(
        cwd,
        &[
            "rev-parse",
            "--is-inside-work-tree",
            "--show-toplevel",
            "HEAD^{commit}",
        ],
    )?;
    let text = String::from_utf8_lossy(&probe.stdout);
    let mut lines = text.trim_end().lines();
    let inside = lines.next();
    if !probe.status.success() && inside.is_none() {
        // Permission/corruption errors should be visible, not mistaken for a non-Git folder.
        let error = String::from_utf8_lossy(&probe.stderr);
        ensure!(error.contains("not a git repository"), "{}", error.trim());
        return Ok(None);
    }
    ensure!(inside == Some("true"), "Select a Git working directory");
    if probe.status.success() {
        let commit = lines
            .next_back()
            .context("Cannot resolve repository HEAD")?;
        let root = lines.collect::<Vec<_>>().join("\n");
        return Ok(Some((root.into(), commit.into())));
    }
    // No commit yet: the longer way finds the empty tree or the real error.
    let root = root(cwd)?;
    let base = base(&root)?;
    Ok(Some((root, base)))
}

/// Desktop repeats this while a conversation is open, and starting a program is
/// slow on Windows, so it asks Git as few times as it can.
pub fn summary(cwd: &Path) -> Result<RepositoryChanges> {
    let found = work_tree(cwd)?;
    let mut result = RepositoryChanges {
        workspace_path: cwd.to_string_lossy().into_owned(),
        is_repository: found.is_some(),
        branch: None,
        github_url: None,
        compare_url: None,
        added: 0,
        removed: 0,
        files: vec![],
    };
    let Some((repo, base)) = found else {
        return Ok(result);
    };
    result.branch = git(&repo, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok();
    let mut files = BTreeMap::new();
    // `--raw` includes mode-only changes, empty files, deletions and conflicts;
    // its rows come first and start with a colon, then the line counts follow.
    let stats = git_raw(
        &repo,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--raw",
            "--numstat",
            "-z",
            &base,
            "--",
        ],
    )?;
    let mut rows = stats.split('\0').filter(|s| !s.is_empty());
    while let Some(row) = rows.next() {
        let changed = |path: &str| ChangedFile {
            path: path.into(),
            added: 0,
            removed: 0,
            binary: false,
            status: "modified".into(),
        };
        if let Some(raw) = row.strip_prefix(':') {
            let path = rows.next().context("Invalid Git filename")?;
            let status = match raw.rsplit(' ').next() {
                Some("A") => "added",
                Some("D") => "deleted",
                Some("U") => "conflict",
                Some("T") => "type",
                _ => "modified",
            };
            // A conflicted file has a second row for its content.
            let file = files.entry(path.to_owned()).or_insert(changed(path));
            file.status = status.into();
            continue;
        }
        let mut parts = row.splitn(3, '\t');
        let added = parts.next().context("Invalid Git diff")?;
        let removed = parts.next().context("Invalid Git diff")?;
        let path = parts.next().context("Invalid Git filename")?;
        let file = files.entry(path.to_owned()).or_insert(changed(path));
        file.added = added.parse().unwrap_or(0);
        file.removed = removed.parse().unwrap_or(0);
        file.binary = added == "-";
    }
    let status = git_raw(
        &repo,
        &["status", "--porcelain=v1", "--untracked-files=all", "-z"],
    )?;
    let mut entries = status.split('\0').filter(|s| !s.is_empty());
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        let code = &entry[..2];
        let path = &entry[3..];
        if code == "??" {
            // Never follow untracked symlinks out of the working tree.
            let (added, binary) = untracked_stats(&repo.join(path))?;
            files.insert(
                path.into(),
                ChangedFile {
                    path: path.into(),
                    added,
                    removed: 0,
                    binary,
                    status: "untracked".into(),
                },
            );
            continue;
        }
        if code.contains('R') || code.contains('C') {
            entries.next();
        }
        let file = files.entry(path.into()).or_insert(ChangedFile {
            path: path.into(),
            added: 0,
            removed: 0,
            binary: false,
            status: "modified".into(),
        });
        if code.contains('U') || code == "AA" || code == "DD" {
            file.status = "conflict".into();
        }
    }
    result.files = files.into_values().collect();
    result.added = result.files.iter().map(|f| f.added).sum();
    result.removed = result.files.iter().map(|f| f.removed).sum();
    result.github_url = git(&repo, &["remote", "get-url", "origin"])
        .ok()
        .and_then(|url| github_url(&url));
    if let (Some(url), Some(branch)) = (&result.github_url, &result.branch) {
        result.compare_url = Some(format!(
            "{url}/compare/{}?expand=1",
            urlencoding::encode(branch)
        ));
    }
    Ok(result)
}

#[derive(Serialize)]
pub struct FileDiff {
    pub patch: String,
    pub notice: Option<String>,
}

pub fn diff(cwd: &Path, path: &str) -> Result<FileDiff> {
    crate::subprocess::check()?;
    diff_at(cwd, path, &base(cwd)?)
}

fn bounded_patch(cwd: &Path, args: &[&str]) -> Result<Option<String>> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let errors = tempfile::tempfile()?;
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(errors.try_clone()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().context("Git output is unavailable")?;
    let (send, receive) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(2_000_001)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = send.send(result);
    });
    let result = receive.recv_timeout(std::time::Duration::from_secs(10));
    if result.as_ref().map_or(true, |result| {
        result
            .as_ref()
            .map_or(true, |bytes| bytes.len() > 2_000_000)
    }) {
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        return Ok(None);
    }
    let bytes = result??;
    let status = child.wait()?;
    let _ = reader.join();
    ensure!(status.success(), "Git diff failed");
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn diff_at(cwd: &Path, path: &str, base: &str) -> Result<FileDiff> {
    let repo = root(cwd)?;
    ensure!(
        !path.is_empty()
            && Path::new(path)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))),
        "Invalid repository file path"
    );
    let status = git_raw(
        &repo,
        &[
            "--literal-pathspecs",
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
            "-z",
            "--",
            path,
        ],
    )?;
    let entry = status
        .split('\0')
        .find(|entry| entry.get(3..) == Some(path));
    ensure!(
        repo.join(path).exists() || entry.is_some(),
        "File is unavailable"
    );
    let untracked = git_raw(
        &repo,
        &[
            "--literal-pathspecs",
            "ls-files",
            "--others",
            "-z",
            "--",
            path,
        ],
    )?;
    if entry.is_some_and(|entry| entry.starts_with("?? "))
        || untracked.split('\0').any(|name| name == path)
    {
        let full = repo.join(path);
        let metadata = std::fs::symlink_metadata(&full)?;
        if metadata.file_type().is_symlink() || metadata.is_dir() || metadata.len() > 2_000_000 {
            return Ok(FileDiff {
                patch: String::new(),
                notice: Some("Symbolic link or large file; inline preview unavailable".into()),
            });
        }
        ensure!(
            !std::fs::symlink_metadata(&full)?.file_type().is_symlink(),
            "Cannot preview a symbolic link"
        );
        ensure!(
            full.canonicalize()?.starts_with(repo.canonicalize()?),
            "File is outside the repository"
        );
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(full)?
            .take(2_000_001)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 2_000_000 {
            return Ok(FileDiff {
                patch: String::new(),
                notice: Some("File exceeds the 2 MB diff preview limit".into()),
            });
        }
        if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
            return Ok(FileDiff {
                patch: String::new(),
                notice: Some("Binary file; inline preview unavailable".into()),
            });
        }
        let content = String::from_utf8_lossy(&bytes);
        let mut patch = format!("@@ -0,0 +1,{} @@\n", content.lines().count());
        for line in content.lines() {
            patch.push('+');
            patch.push_str(line);
            patch.push('\n');
        }
        return Ok(FileDiff {
            patch,
            notice: None,
        });
    }
    let Some(patch) = bounded_patch(
        &repo,
        &[
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--unified=3",
            base,
            "--",
            path,
        ],
    )?
    else {
        return Ok(FileDiff {
            patch: String::new(),
            notice: Some("Diff exceeded the 2 MB or 10 second preview limit".into()),
        });
    };
    if patch.contains("Binary files ") {
        return Ok(FileDiff {
            patch: String::new(),
            notice: Some("Binary file; inline preview unavailable".into()),
        });
    }
    if patch.len() > 2_000_000 {
        return Ok(FileDiff {
            patch: String::new(),
            notice: Some("Diff is too large for inline preview".into()),
        });
    }
    Ok(FileDiff {
        patch,
        notice: None,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedFileDiff {
    pub patch: String,
    pub notice: Option<String>,
    pub baseline_oid: Option<String>,
    pub baseline: String,
    pub status: String,
}

pub fn scoped_diff(cwd: &Path, full: &Path) -> Result<ScopedFileDiff> {
    if !super::session::branches(cwd)?.is_repository {
        return Ok(ScopedFileDiff {
            patch: String::new(),
            notice: Some("No Git baseline for this folder".into()),
            baseline_oid: None,
            baseline: "none".into(),
            status: "not-git".into(),
        });
    }
    let repo = root(cwd)?.canonicalize()?;
    let relative = full
        .strip_prefix(&repo)
        .context("File is outside the repository")?
        .to_string_lossy()
        .replace('\\', "/");
    let (oid, baseline) = baseline(&repo)?;
    let untracked = git_raw(
        &repo,
        &[
            "--literal-pathspecs",
            "ls-files",
            "--others",
            "-z",
            "--",
            &relative,
        ],
    )?;
    let untracked = untracked.split('\0').any(|path| path == relative);
    let result = diff_at(&repo, &relative, &oid)?;
    let status = if untracked {
        "untracked"
    } else if result.patch.is_empty() && result.notice.is_none() {
        "unchanged"
    } else {
        "modified"
    };
    Ok(ScopedFileDiff {
        patch: result.patch,
        notice: result.notice,
        baseline_oid: Some(oid),
        baseline: baseline.into(),
        status: status.into(),
    })
}

#[cfg(windows)]
fn windows_argument(value: &str) -> String {
    let mut quoted = String::from("\"");
    let mut slashes = 0;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        quoted.extend(std::iter::repeat_n(
            '\\',
            if ch == '"' { slashes * 2 + 1 } else { slashes },
        ));
        quoted.push(ch);
        slashes = 0;
    }
    quoted.extend(std::iter::repeat_n('\\', slashes * 2));
    quoted.push('"');
    quoted
}

/// Launch a console with its own standard handles, independent of Desktop logging.
#[cfg(windows)]
pub fn open_console(cwd: &Path, program: &Path, args: &[&str]) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            window: *mut std::ffi::c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }
    let wide = |value: &std::ffi::OsStr| value.encode_wide().chain(Some(0)).collect::<Vec<_>>();
    let program = wide(program.as_os_str());
    let cwd = wide(cwd.as_os_str());
    let parameters = args
        .iter()
        .map(|arg| windows_argument(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let parameters = wide(std::ffi::OsStr::new(&parameters));
    let operation = wide(std::ffi::OsStr::new("open"));
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            program.as_ptr(),
            parameters.as_ptr(),
            cwd.as_ptr(),
            1,
        )
    };
    anyhow::ensure!(
        result > 32,
        "Could not open system terminal (Windows error {result})"
    );
    Ok(())
}

pub fn open_workspace(cwd: &Path, action: &str) -> Result<()> {
    crate::subprocess::check()?;
    match action {
        "explorer" => {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            open::that(cwd)?;
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                let _ = cwd;
                anyhow::bail!("Opening system file explorer is not supported on mobile");
            }
        }
        "github" | "compare" => {
            let info = summary(cwd)?;
            let url = if action == "github" {
                info.github_url
            } else {
                info.compare_url
            };
            let target_url = url.context("A GitHub origin and a named branch are required")?;
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            open::that(target_url)?;
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                let _ = target_url;
                anyhow::bail!("Opening external browser is not supported on mobile");
            }
        }
        "terminal" => {
            #[cfg(windows)]
            {
                open_console(
                    cwd,
                    Path::new("powershell.exe"),
                    &["-NoLogo", "-NoProfile", "-NoExit"],
                )?;
            }
            #[cfg(target_os = "macos")]
            {
                std::process::Command::new("open")
                    .args(["-a", "Terminal"])
                    .arg(cwd)
                    .spawn()?;
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                std::process::Command::new("x-terminal-emulator")
                    .current_dir(cwd)
                    .spawn()?;
            }
        }
        _ => anyhow::bail!("Unknown workspace action"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn console_arguments_preserve_literal_windows_paths() {
        assert_eq!(
            windows_argument("中文 space & test"),
            "\"中文 space & test\""
        );
        assert_eq!(windows_argument("a\\\"b\\"), "\"a\\\\\\\"b\\\\\"");
        assert_eq!(windows_argument(""), "\"\"");
    }
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]).unwrap();
        git(dir.path(), &["config", "user.name", "Test"]).unwrap();
        git(dir.path(), &["config", "user.email", "test@example.com"]).unwrap();
        for file in ["modified.txt", "deleted.txt", "staged.txt", "canceled.txt"] {
            std::fs::write(dir.path().join(file), "old\n").unwrap();
        }
        git(dir.path(), &["add", "."]).unwrap();
        git(dir.path(), &["commit", "-m", "initial"]).unwrap();
        dir
    }
    #[test]
    fn scoped_diff_reports_baseline_unchanged_untracked_and_non_git() {
        let dir = fixture();
        let cwd = dir.path().canonicalize().unwrap();
        let unchanged = scoped_diff(&cwd, &cwd.join("canceled.txt")).unwrap();
        assert_eq!(unchanged.status, "unchanged");
        assert_eq!(unchanged.baseline, "head");
        assert_eq!(
            unchanged.baseline_oid.as_deref(),
            Some(git(&cwd, &["rev-parse", "HEAD"]).unwrap().as_str())
        );
        std::fs::write(cwd.join("canceled.txt"), "staged\n").unwrap();
        git(&cwd, &["add", "canceled.txt"]).unwrap();
        std::fs::write(cwd.join("canceled.txt"), "old\n").unwrap();
        assert_eq!(
            scoped_diff(&cwd, &cwd.join("canceled.txt")).unwrap().status,
            "unchanged"
        );
        std::fs::write(cwd.join("new [literal].txt"), "new\n").unwrap();
        let new = scoped_diff(&cwd, &cwd.join("new [literal].txt")).unwrap();
        assert_eq!(new.status, "untracked");
        assert!(new.patch.contains("+new"));
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(
            scoped_diff(plain.path(), &plain.path().join("file"))
                .unwrap()
                .status,
            "not-git"
        );
        git(plain.path(), &["init"]).unwrap();
        std::fs::write(plain.path().join("file"), "new").unwrap();
        let path = plain.path().canonicalize().unwrap();
        assert_eq!(
            scoped_diff(&path, &path.join("file")).unwrap().baseline,
            "empty-tree"
        );
    }

    #[test]
    fn lists_staged_unstaged_untracked_deleted_binary_and_canceled_changes() {
        let dir = fixture();
        let root = dir.path();
        std::fs::write(root.join("modified.txt"), "new\nmore\n").unwrap();
        std::fs::remove_file(root.join("deleted.txt")).unwrap();
        std::fs::write(root.join("staged.txt"), "staged\n").unwrap();
        std::fs::write(root.join("canceled.txt"), "staged\n").unwrap();
        git(root, &["add", "staged.txt", "canceled.txt"]).unwrap();
        std::fs::write(root.join("canceled.txt"), "old\n").unwrap();
        std::fs::write(root.join("new file 中文.txt"), "new\n").unwrap();
        std::fs::write(root.join("binary.png"), [0, 1, 2]).unwrap();
        std::fs::write(root.join("empty.txt"), "").unwrap();
        let state = summary(root).unwrap();
        assert_eq!(state.files.len(), 7);
        assert_eq!(state.added, 4);
        assert_eq!(state.removed, 3);
        assert_eq!(
            state
                .files
                .iter()
                .find(|f| f.path == "deleted.txt")
                .unwrap()
                .status,
            "deleted"
        );
        assert!(
            state
                .files
                .iter()
                .find(|f| f.path == "binary.png")
                .unwrap()
                .binary
        );
        assert!(diff(root, "binary.png").unwrap().notice.is_some());
        assert!(diff(root, "new file 中文.txt")
            .unwrap()
            .patch
            .contains("+new"));
        assert!(diff(root, "staged.txt").unwrap().patch.contains("+staged"));
        assert!(diff(root, "modified.txt").unwrap().patch.contains("+more"));
        assert!(diff(root, "../secret").is_err());
        assert!(diff(root, "--output=evil").is_err());
    }
    #[test]
    fn lists_conflicts_renames_and_unusual_names_from_a_subfolder() {
        let repo = fixture();
        let root = repo.path();
        for (name, text) in [("both.txt", "start\n"), ("old.txt", "text\n")] {
            std::fs::write(root.join(name), text).unwrap();
        }
        git(root, &["add", "."]).unwrap();
        git(root, &["commit", "-m", "files"]).unwrap();
        git(root, &["checkout", "-b", "other"]).unwrap();
        std::fs::write(root.join("both.txt"), "other\n").unwrap();
        git(root, &["commit", "-am", "other"]).unwrap();
        git(root, &["checkout", "main"]).unwrap();
        std::fs::write(root.join("both.txt"), "main\n").unwrap();
        git(root, &["commit", "-am", "main"]).unwrap();
        assert!(git(root, &["merge", "other"]).is_err());
        git(root, &["mv", "old.txt", "new.txt"]).unwrap();
        std::fs::create_dir(root.join("sub dir")).unwrap();
        std::fs::write(root.join("sub dir/\u{6587}.txt"), "a\nb\n").unwrap();

        let changes = summary(&root.join("sub dir")).unwrap();
        assert_eq!(changes.branch.as_deref(), Some("main"));
        let found: Vec<_> = changes
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.status.as_str(), f.removed))
            .collect();
        assert_eq!(
            found,
            [
                ("both.txt", "conflict", 0),
                ("new.txt", "added", 0),
                ("old.txt", "deleted", 1),
                ("sub dir/\u{6587}.txt", "untracked", 0),
            ]
        );
        assert_eq!(changes.files[3].added, 2);
        assert!(
            !summary(tempfile::tempdir().unwrap().path())
                .unwrap()
                .is_repository
        );
    }

    #[test]
    fn unborn_repo_and_worktrees_use_their_own_changes() {
        let empty = tempfile::tempdir().unwrap();
        git(empty.path(), &["init", "-b", "main"]).unwrap();
        std::fs::write(empty.path().join("new.txt"), "first\n").unwrap();
        git(empty.path(), &["add", "."]).unwrap();
        assert_eq!(summary(empty.path()).unwrap().added, 1);
        let source = fixture();
        let worktree = super::super::session::prepare(source.path(), Some("main"), true).unwrap();
        std::fs::write(worktree.path.join("modified.txt"), "only in worktree\n").unwrap();
        assert!(summary(source.path()).unwrap().files.is_empty());
        assert_eq!(summary(&worktree.path).unwrap().files.len(), 1);
        std::fs::write(worktree.path.join("modified.txt"), "old\n").unwrap();
        worktree.cleanup();
    }
    #[test]
    fn github_links_are_normalized_and_do_not_accept_other_hosts_or_credentials() {
        assert_eq!(
            github_url("git@github.com:org/repo.git").as_deref(),
            Some("https://github.com/org/repo")
        );
        assert_eq!(
            github_url("https://github.com/org/repo.git").as_deref(),
            Some("https://github.com/org/repo")
        );
        assert!(github_url("https://token@github.com/org/repo").is_none());
        assert!(github_url("https://github.com.evil/org/repo").is_none());
        assert!(github_url("https://github.com/../repo").is_none());
    }
}
