use super::*;
use std::fs;

fn sh(root: &Path, args: &[&str]) {
    let done = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-C",
        ])
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "{args:?}: {done:?}");
}

fn repository() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    sh(&root, &["init", "--quiet"]);
    fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
    for name in ["clean.rs", "dirty.rs", "gone.rs"] {
        fs::write(root.join(name), "one\ntwo\nthree\n").unwrap();
    }
    sh(&root, &["add", "."]);
    sh(&root, &["commit", "--quiet", "-m", "fixture"]);
    (dir, root)
}

async fn observe(root: &Path, act: impl FnOnce()) -> (Option<Value>, Vec<PathBuf>) {
    let before = before(&[("python3 edit.py", root)]).await;
    act();
    let (changes, omitted) = before.changes().await;
    let mut shown = Vec::new();
    let value = report(
        &changes,
        omitted,
        root,
        |path| !path.ends_with("secret.rs"),
        |change| {
            if change.updates_a_read() {
                shown.push(change.path.clone());
            }
        },
    );
    (value, shown)
}

#[tokio::test]
async fn a_command_reports_what_it_changed_and_only_that() {
    let (_dir, root) = repository();
    // The user's own uncommitted work is not the command's doing.
    fs::write(root.join("dirty.rs"), "one\nmine\nthree\n").unwrap();
    fs::write(root.join("untouched.txt"), "draft\n").unwrap();
    let (value, shown) = observe(&root, || {
        fs::write(root.join("clean.rs"), "one\n2\nthree\n").unwrap();
        fs::write(root.join("dirty.rs"), "one\nmine\n3\n").unwrap();
        fs::write(root.join("new.txt"), "a\nb\n").unwrap();
        fs::write(root.join("ignored.txt"), "x").unwrap();
        fs::write(root.join("blob.bin"), [0, 1, 2]).unwrap();
        fs::remove_file(root.join("gone.rs")).unwrap();
    })
    .await;
    let value = value.unwrap();
    assert_eq!(
        summary(&value),
        [
            "blob.bin (created)",
            "clean.rs (+1 -1)",
            "dirty.rs (+1 -1)",
            "gone.rs (deleted, -3)",
            "new.txt (created, +2)",
        ]
    );
    let text = model_text(&value).unwrap();
    assert!(
        text.contains("clean.rs (+1 -1)\n@@ line 1 @@\n one\n-two\n+2\n three\n"),
        "{text}"
    );
    assert!(text.contains(" mine\n-three\n+3\n"), "{text}");
    assert!(!text.contains("-mine") && !text.contains("+a"), "{text}");
    assert_eq!(shown, [root.join("clean.rs"), root.join("dirty.rs")]);
}

#[tokio::test]
async fn rewriting_the_same_bytes_or_committing_is_no_change() {
    let (_dir, root) = repository();
    fs::write(root.join("dirty.rs"), "mine\n").unwrap();
    let (value, _) = observe(&root, || {
        fs::write(root.join("dirty.rs"), "mine\n").unwrap();
        fs::write(root.join("clean.rs"), "one\ntwo\nthree\n").unwrap();
        sh(&root, &["commit", "--quiet", "-am", "work"]);
    })
    .await;
    assert!(value.is_none(), "{value:?}");
}

#[tokio::test]
async fn an_undone_edit_is_shown_with_what_was_lost() {
    let (_dir, root) = repository();
    fs::write(root.join("dirty.rs"), "one\nmine\nthree\n").unwrap();
    let (value, _) = observe(&root, || sh(&root, &["checkout", "--", "."])).await;
    let text = model_text(&value.unwrap()).unwrap();
    assert!(text.contains("-mine\n+two"), "{text}");
}

#[tokio::test]
async fn hidden_and_long_changes_are_named_without_their_text() {
    let (_dir, root) = repository();
    fs::write(root.join("secret.rs"), "old\n").unwrap();
    let long = |c: &str| format!("{}\n", c.repeat(400)).repeat(20);
    fs::write(root.join("long.rs"), long("a")).unwrap();
    let (value, shown) = observe(&root, || {
        fs::write(root.join("secret.rs"), "token\n").unwrap();
        fs::write(root.join("long.rs"), long("b")).unwrap();
    })
    .await;
    let text = model_text(&value.unwrap()).unwrap();
    assert!(
        text.contains("long.rs (+20 -20); diff too long, not shown"),
        "{text}"
    );
    assert!(text.ends_with("\nsecret.rs"), "{text}");
    assert!(!text.contains("token") && !text.contains("bbb"));
    assert!(shown.is_empty());
}

#[tokio::test]
async fn many_files_are_counted() {
    let (_dir, root) = repository();
    let (value, _) = observe(&root, || {
        for i in 0..25 {
            fs::write(root.join(format!("f{i:02}")), "x\n").unwrap();
        }
    })
    .await;
    let lines = summary(&value.unwrap());
    assert_eq!(lines.len(), MAX_FILES + 1);
    assert_eq!(lines.last().unwrap(), "5 more files");
}

#[tokio::test]
async fn another_checkout_is_followed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let away = tempfile::tempdir().unwrap();
    let away = away.path().canonicalize().unwrap();
    let other = away.join("other repo");
    fs::create_dir(&other).unwrap();
    sh(&other, &["init", "--quiet"]);
    sh(&root, &["init", "--quiet"]);
    let command = format!("set -e\ncd '{}' && touch new.txt", other.display());
    let seen = before(&[(&command, &root)]).await;
    fs::write(other.join("new.txt"), "x\n").unwrap();
    let (changes, _) = seen.changes().await;
    assert_eq!(changes.len(), 1);
    assert_eq!(
        (changes[0].kind, &changes[0].path),
        ("created", &other.join("new.txt"))
    );
}

#[tokio::test]
async fn reading_commands_are_not_observed() {
    let (_dir, root) = repository();
    assert!(before(&[("git log --oneline | head -3", &root)])
        .await
        .is_empty());
}

/// Two writes within one clock tick leave the same stamp.
#[test]
fn a_change_with_an_equal_stamp_is_found_in_a_fresh_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    fs::write(&path, "two\n").unwrap();
    for (age, expected) in [(0, 1), (60, 0)] {
        let project = Project {
            root: dir.path().to_owned(),
            scanned: SystemTime::now() + Duration::from_secs(age),
            files: scan(dir.path()).unwrap(),
            kept: HashMap::from([(path.clone(), b"one\n".to_vec())]),
        };
        let mut changes = Vec::new();
        project.compare(&mut changes, &mut 0);
        assert_eq!(changes.len(), expected);
    }
}

/// iOS has no `git` to ask, and a project need not be a repository.
#[tokio::test]
async fn a_folder_without_git_is_observed_too() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::write(root.join(".gitignore"), "out/\n").unwrap();
    fs::write(root.join("a.txt"), "one\n").unwrap();
    let (value, _) = observe(&root, || {
        fs::write(root.join("a.txt"), "two\n").unwrap();
        fs::create_dir(root.join("out")).unwrap();
        fs::write(root.join("out/log"), "x").unwrap();
    })
    .await;
    let text = model_text(&value.unwrap()).unwrap();
    assert!(
        text.ends_with("a.txt (+1 -1)\n@@ line 1 @@\n-one\n+two"),
        "{text}"
    );
}

/// A change outside the kept files must not be shown as a whole new file.
#[test]
fn an_unkept_file_is_only_named() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    fs::write(root.join("a.txt"), "one\n").unwrap();
    let project = Project {
        scanned: SystemTime::now(),
        files: scan(&root).unwrap(),
        kept: HashMap::new(),
        root,
    };
    fs::write(project.root.join("a.txt"), "second\n").unwrap();
    let root = project.root.clone();
    let mut changes = Vec::new();
    project.compare(&mut changes, &mut 0);
    let value = report(&changes, 0, &root, |_| true, |_| panic!("no diff")).unwrap();
    assert_eq!(summary(&value), ["a.txt"]);
}

#[test]
fn only_a_literal_leading_directory_is_followed() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    let sub = Some(dir.path().join("sub"));
    for command in [
        "cd sub && ls",
        "cd \"sub\"; ls",
        "# note\nset -eu\ncd sub\nls",
    ] {
        assert_eq!(leading_directory(command, dir.path()), sub, "{command}");
    }
    for command in ["cd $X && ls", "ls; cd sub", "cd missing", "cd a b"] {
        assert_eq!(leading_directory(command, dir.path()), None, "{command}");
    }
}

/// Closing a second handle to a database in use would drop SQLite's locks.
#[tokio::test]
async fn databases_in_use_are_not_opened() {
    let (_dir, root) = repository();
    let db = rusqlite::Connection::open(root.join("live.db")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x);")
        .unwrap();
    assert!(read(&root.join("live.db")).is_none());
}

#[tokio::test]
async fn versions_are_recorded_for_rewind_but_not_shown_to_the_model() {
    let (_dir, root) = repository();
    let (value, _) = observe(&root, || {
        fs::write(root.join("clean.rs"), "one\n2\nthree\n").unwrap();
        fs::write(root.join("new.rs"), "new\n").unwrap();
        fs::remove_file(root.join("gone.rs")).unwrap();
    })
    .await;
    let value = value.unwrap();
    let digest = |text: &str| json!(file_change::digest(text.as_bytes()));
    let baseline = |name: &str| {
        let files = value["files"].as_array().unwrap();
        files.iter().find(|file| file["path"] == name).unwrap()["baseline"].clone()
    };
    let old = digest("one\ntwo\nthree\n");
    assert_eq!(
        baseline("clean.rs"),
        json!({"before":old,"after":digest("one\n2\nthree\n")})
    );
    assert_eq!(baseline("gone.rs"), json!({"before":old,"after":null}));
    assert!(baseline("new.rs").is_null());
    assert!(!model_text(&value).unwrap().contains(old.as_str().unwrap()));
}

#[tokio::test]
async fn a_diff_hides_credentials_and_leaves_ordinary_code_alone() {
    let (_dir, root) = repository();
    let server = root.join("server.yaml");
    fs::write(&server, "{\"auth\": {\"type\": \"x\", \"password\": \"first-secret\"}}\n").unwrap();
    fs::write(root.join("dirty.rs"), "one\nlet token: String = a;\n").unwrap();
    let (value, shown) = observe(&root, || {
        fs::write(&server, "{\"auth\": {\"type\": \"y\", \"password\": \"second-secret\"}}\n").unwrap();
        fs::write(root.join("clean.rs"), "let api_key = \"sk1234567890\";\n").unwrap();
        fs::write(root.join("dirty.rs"), "two\nlet token: String = a;\n").unwrap();
    })
    .await;
    let text = model_text(&value.unwrap()).unwrap();
    for secret in ["first-secret", "second-secret", "sk1234567890"] {
        assert!(!text.contains(secret), "{text}");
    }
    assert!(text.contains("\"type\": \"y\", \"password\": \"[REDACTED]\""), "{text}");
    assert!(text.contains("let token: String = a;"), "{text}");
    // The model has not seen the masked files as they are.
    assert_eq!(shown, [root.join("dirty.rs")]);
}
