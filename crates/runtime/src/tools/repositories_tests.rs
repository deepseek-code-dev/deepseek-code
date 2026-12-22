use super::*;

fn checkout(dir: &Path, remotes: &[(&str, &str)]) {
    let git = dir.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let config: String = remotes
        .iter()
        .map(|(name, url)| format!("[remote \"{name}\"]\n\turl = {url}\n\tfetch = +refs/*\n"))
        .collect();
    std::fs::write(git.join("config"), format!("[core]\n\tbare = false\n{config}")).unwrap();
}

fn paths(found: &[Repository]) -> Vec<&Path> {
    found.iter().map(|one| one.path.as_path()).collect()
}

#[test]
fn addresses_of_one_repository_share_a_key() {
    for url in [
        "git@github.com:io-nexus/java-db.git",
        "https://github.com/io-nexus/java-db",
        "https://user:token@github.com/io-nexus/java-db.git/",
        "ssh://git@ssh.github.com:443/IO-Nexus/java-db.git",
        "git://github.com/io-nexus/java-db?x=1",
    ] {
        assert_eq!(remote_key(url).as_deref(), Some("github.com/io-nexus/java-db"), "{url}");
    }
    for url in ["/srv/java-db", "../java-db", "C:\\code\\db", "file:///srv/db", "git@$HOST:a/b", "demo"] {
        assert_eq!(remote_key(url), None, "{url}");
    }
}

#[test]
fn credentials_never_reach_the_index() {
    for (url, kept) in [
        ("https://me:secret@host/a/b.git", "https://host/a/b.git"),
        ("https://secret@host/a/b?token=secret", "https://host/a/b"),
        ("ssh://git:secret@host:22/a/b", "ssh://git@host:22/a/b"),
        ("git@host:a/b.git", "git@host:a/b.git"),
    ] {
        assert_eq!(without_credentials(url), kept);
    }
}

#[test]
fn only_clone_commands_are_recognized() {
    let one = |command: &str| {
        let found = clones(command);
        assert_eq!(found.len(), 1, "{command}");
        (found[0].url.clone(), found[0].target.clone())
    };
    let url = "git@h.com:a/b.git";
    assert_eq!(one(&format!("cd x && git clone {url} 2>&1; echo $?")), (url.into(), None));
    assert_eq!(
        one(&format!("GIT_SSH=x sudo git -c a=b -C /d clone --depth 1 -b dev '{url}' to > /dev/null")),
        (url.into(), Some("to".into()))
    );
    assert_eq!(
        one(&format!("if [ -d b ]; then :; else git clone \\\n {url} \"my dir\"; fi")),
        (url.into(), Some("my dir".into()))
    );
    assert_eq!(one("(gh repo clone a/b)"), ("https://github.com/a/b".into(), None));
    for command in [
        "echo 'git clone git@h.com:a/b'",
        "ssh host \"git clone git@h.com:a/b\"",
        "cat > run.sh <<'EOF'\ngit clone git@h.com:a/b\nEOF",
        "git log --grep clone",
        "docker run x git clone git@h.com:a/b",
        "rg 'git clone'",
    ] {
        assert!(clones(command).is_empty(), "{command}");
    }
}

#[test]
fn a_scan_finds_checkouts_and_search_follows_the_disk() {
    let root = tempfile::tempdir().unwrap();
    let (data, code) = (root.path().join("data-dir"), root.path().join("code"));
    let db = code.join("nexus/java-db");
    checkout(&db, &[("origin", "git@gitee.com:ppnt/java-db.git"), ("github", "https://t@github.com/io-nexus/java-db.git")]);
    checkout(&code.join("modules/tool"), &[]);
    checkout(&code.join("app/node_modules/dep"), &[]);
    // A linked worktree and a submodule, whose `.git` are files.
    let meta = db.join(".git/worktrees/fix");
    std::fs::create_dir_all(&meta).unwrap();
    std::fs::write(meta.join("HEAD"), "0123456789abcdef\n").unwrap();
    std::fs::write(meta.join("commondir"), "../..\n").unwrap();
    let fix = code.join("nexus/a-fix");
    std::fs::create_dir_all(&fix).unwrap();
    std::fs::write(fix.join(".git"), format!("gitdir: {}\n", meta.display())).unwrap();
    let sub = db.join("sub");
    std::fs::create_dir_all(db.join(".git/modules/sub")).unwrap();
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join(".git"), "gitdir: ../.git/modules/sub\n").unwrap();

    let roots = [(code.clone(), 4)];
    let budget = Duration::from_secs(30);
    assert_eq!(scan(&data, &roots, budget).unwrap(), 3);
    let found = search(&data, "JAVA-DB").unwrap();
    assert_eq!(paths(&found), [&db, &fix], "the repository precedes its worktree");
    assert_eq!(found[0].branch, "main");
    assert_eq!(found[0].remotes[1].1, "https://github.com/io-nexus/java-db.git");
    assert_eq!(found[1].branch, "detached at 01234567");
    assert_eq!(found[1].worktree_of, db.canonicalize().ok());
    let text = render(&found);
    assert_eq!(text.matches("github").count(), 2, "{text}");
    assert_eq!(search(&data, "ssh://git@github.com/io-nexus/java-db").unwrap().len(), 2);
    assert_eq!(paths(&search(&data, "tool").unwrap()), [code.join("modules/tool")]);

    // The branch is read when shown, and a deleted checkout disappears.
    std::fs::write(db.join(".git/HEAD"), "ref: refs/heads/feat/x\n").unwrap();
    assert_eq!(search(&data, "nexus/java-db").unwrap()[0].branch, "feat/x");
    std::fs::remove_dir_all(&fix).unwrap();
    assert_eq!(paths(&search(&data, "").unwrap()).len(), 2);

    choose_folder(&data, &code.join("nexus"), Some(false)).unwrap();
    assert!(search(&data, "java-db").unwrap().is_empty());
    choose_folder(&data, &db, Some(true)).unwrap();
    assert_eq!(search(&data, "java-db").unwrap().len(), 1, "the closer choice wins");
}

#[test]
fn a_clone_is_answered_once_with_the_local_checkout() {
    let root = tempfile::tempdir().unwrap();
    let (data, code) = (root.path().join("data-dir"), root.path().join("code"));
    std::fs::create_dir_all(&data).unwrap();
    checkout(&code.join("java-db"), &[("github", "git@github.com:io-nexus/java-db.git")]);
    scan(&data, &[(code.clone(), 2)], Duration::from_secs(30)).unwrap();
    let ask = |session: &str, command: &str| notice(&data, session, &clones(command));
    let command = "git clone https://github.com/io-nexus/java-db.git && cd java-db";
    let text = ask("one", command).unwrap();
    assert!(text.starts_with("Nothing was run") && text.contains(&*code.join("java-db").to_string_lossy()));
    assert!(ask("one", command).is_none(), "the same command then proceeds");
    assert!(ask("two", command).is_some(), "another session is told too");
    assert!(ask("three", "git clone https://github.com/io-nexus/other.git").is_none());
    // Another remote under the same name is another repository.
    assert!(ask("three", "git clone https://gitee.com/io-nexus/java-db.git").is_none());
    checkout(&code.join("java-db"), &[("github", "git@github.com:io-nexus/moved.git")]);
    assert!(ask("three", command).is_none(), "the remotes are read again");
}

#[test]
fn folders_are_made_absolute() {
    let cwd = Path::new("/work/here");
    assert_eq!(absolute("../code/./x", cwd).unwrap(), Path::new("/work/code/x"));
    assert_eq!(absolute("/srv", cwd).unwrap(), Path::new("/srv"));
    assert!(absolute("~/x", cwd).unwrap().is_absolute());
}

#[test]
fn folders_a_command_visits_are_noticed() {
    let root = tempfile::tempdir().unwrap();
    let (one, two) = (root.path().join("one"), root.path().join("two"));
    std::fs::create_dir_all(&one).unwrap();
    std::fs::create_dir_all(&two).unwrap();
    let command = format!("(cd one && ls); git -C '{}' status; echo cd two; cd missing", two.display());
    assert_eq!(visited(&command, root.path()), [one, two]);
}
