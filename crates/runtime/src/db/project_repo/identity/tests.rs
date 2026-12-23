use super::*;
use crate::db::session_store::{ProjectEdit, Projects, Stores};
use std::fs;

fn marker(path: &Path) -> std::path::PathBuf {
    path.join(DIR).join(MARKER)
}

#[test]
fn rename_keeps_identity_and_session_subdirectory_but_copy_is_separate() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let original = root.path().join("repo");
    fs::create_dir_all(original.join("src"))?;
    let project = db.open_workspace(&original)?;
    let json: serde_json::Value = serde_json::from_slice(&fs::read(marker(&original))?)?;
    assert_eq!(
        json,
        serde_json::json!({"version": 1, "project_id":project.id})
    );
    assert_eq!(Uuid::parse_str(&project.id)?.get_version_num(), 4);
    let id = Uuid::new_v4().to_string();
    let session = db.create_code_session(&original.join("src"), "model", "provider", &id)?;
    assert_eq!(
        session.code_selection()?.0.project_id.as_ref(),
        Some(&project.id)
    );
    assert!(!marker(&original.join("src")).exists());
    let moved = root.path().join("moved 项目");
    fs::rename(&original, &moved)?;
    db.reconnect_workspace(&moved, Some("unrelated"))?;
    assert!(session.workspace().is_err());
    db.reconnect_workspace(&moved.join("src"), Some(&id))?;
    assert_eq!(
        session.workspace()?.canonicalize()?,
        moved.join("src").canonicalize()?
    );
    assert_eq!(db.open_workspace(&moved.join("src"))?.id, project.id);
    let copy = root.path().join("copy");
    fs::create_dir_all(copy.join(DIR))?;
    fs::copy(marker(&moved), marker(&copy))?;
    assert!(db.trusted_workspace(&copy)?.is_none());
    let separate = db.open_workspace(&copy)?;
    assert_ne!(separate.id, project.id);
    assert_eq!(db.trusted_workspace(&copy)?.unwrap().id, separate.id);
    assert_eq!(db.trusted_workspace(&moved)?.unwrap().id, project.id);
    assert_eq!(db.projects()?.len(), 2);
    Ok(())
}

#[test]
fn forged_moved_or_deleted_project_cannot_expose_notes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let dir = root.path().join("project");
    fs::create_dir(&dir)?;
    let project = db.open_workspace(&dir)?;
    let bytes = fs::read(marker(&dir))?;
    fs::write(marker(&dir), b"{}")?;
    assert!(db.open_workspace(&dir).is_err());
    assert_eq!(fs::read(marker(&dir))?, b"{}");
    let moved = root.path().join("moved");
    fs::rename(&dir, &moved)?;
    let fake = root.path().join("fake");
    fs::create_dir_all(fake.join(DIR))?;
    fs::write(marker(&fake), &bytes)?;
    assert!(db.open_workspace(&fake).is_err());
    assert_eq!(fs::read(marker(&fake))?, bytes);
    fs::create_dir_all(db.data_dir().join("data/memory/projects").join(&project.id))?;
    db.delete_project(&project.id)?;
    assert!(db.open_workspace(&fake).is_err());
    Ok(())
}

#[test]
fn independent_data_roots_adopt_the_same_complete_marker() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("project");
    fs::create_dir(&dir)?;
    let stores = (0..4)
        .map(|i| Stores::open(&root.path().join(format!("db-{i}"))))
        .collect::<Result<Vec<_>>>()?;
    let barrier = std::sync::Barrier::new(stores.len());
    std::thread::scope(|scope| {
        let threads = stores
            .iter()
            .map(|db| {
                scope.spawn(|| {
                    barrier.wait();
                    db.open_workspace(&dir)
                })
            })
            .collect::<Vec<_>>();
        for thread in threads {
            assert_eq!(
                thread.join().unwrap()?.id,
                read(&SafeDir::root(&dir)?)?.unwrap()
            );
        }
        Ok::<_, anyhow::Error>(())
    })?;
    assert_eq!(fs::read_dir(dir.join(DIR))?.count(), 1);
    Ok(())
}

#[test]
fn parallel_first_open_and_trusted_multi_root_edit_keep_one_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let dir = root.path().join("project");
    let extra = root.path().join("shared");
    fs::create_dir(&dir)?;
    fs::create_dir(&extra)?;
    let ids = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| db.open_workspace(&dir)))
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap().map(|p| p.id))
            .collect::<Result<Vec<_>>>()
    })?;
    assert!(ids.iter().all(|id| id == &ids[0]));
    assert_eq!(db.projects()?.len(), 1);
    let paths = vec![
        dir.to_str().unwrap().to_owned(),
        extra.to_str().unwrap().to_owned(),
    ];
    db.edit_project(
        &ids[0],
        &ProjectEdit {
            folders: Some(paths.clone()),
            ..Default::default()
        },
    )?;
    assert!(db.open_workspace(&dir).is_err());
    db.trust_project(&ids[0], &paths)?;
    let shared = db.open_workspace(&dir)?;
    assert_eq!(shared.folders.len(), 2);
    assert_eq!(shared.id, ids[0]);
    let child = extra.join("src");
    fs::create_dir(&child)?;
    assert_eq!(db.open_workspace(&extra)?.id, shared.id);
    let session =
        db.create_code_session(&child, "model", "provider", &Uuid::new_v4().to_string())?;
    assert_eq!(
        session.code_selection()?.0.project_id.as_ref(),
        Some(&shared.id)
    );
    assert_eq!(session.workspace()?.canonicalize()?, child.canonicalize()?);
    fs::rename(&dir, root.path().join("renamed"))?;
    assert_eq!(
        db.open_workspace(&root.path().join("renamed"))?.id,
        shared.id
    );
    assert_eq!(session.workspace()?.canonicalize()?, child.canonicalize()?);
    assert!(!marker(&extra).exists());
    assert!(!marker(&child).exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn read_only_root_is_pinned_and_redirected_settings_are_refused() -> Result<()> {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let dir = root.path().join("project");
    let outside = root.path().join("outside");
    fs::create_dir(&dir)?;
    fs::create_dir(&outside)?;
    symlink(&outside, dir.join(DIR))?;
    assert!(db.open_workspace(&dir).is_err());
    assert!(!outside.join(MARKER).exists());
    fs::remove_file(dir.join(DIR))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555))?;
    let opened = db.open_workspace(&dir);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))?;
    let project = opened?;
    assert_eq!(db.trusted_workspace(&dir)?.unwrap().id, project.id);
    fs::rename(&dir, root.path().join("old"))?;
    fs::create_dir(&dir)?;
    assert!(db.trusted_workspace(&dir).is_err());
    Ok(())
}

#[test]
fn the_marker_does_not_make_a_repository_look_changed() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let repo = root.path().join("repo");
    let nested = repo.join("packages/app");
    fs::create_dir_all(&nested)?;
    let git = |args: &[&str]| -> Result<String> {
        let output = std::process::Command::new("git").arg("-C").arg(&repo).args(args).output()?;
        ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        Ok(String::from_utf8(output.stdout)?)
    };
    git(&["init", "-q"])?;
    // An existing list without a final line break keeps its own patterns.
    fs::write(repo.join(".git/info/exclude"), "/build")?;
    fs::write(repo.join("build"), "output")?;
    db.open_workspace(&nested)?;
    db.open_workspace(&nested)?;
    assert!(marker(&nested).is_file());
    assert_eq!(git(&["status", "--porcelain", "--untracked-files=all"])?, "");
    assert_eq!(
        fs::read_to_string(repo.join(".git/info/exclude"))?,
        format!("/build\n{MARKER}\n")
    );
    // Only the marker is hidden, not what the user keeps next to it.
    fs::write(nested.join(DIR).join("notes.md"), "text")?;
    assert_eq!(
        git(&["status", "--porcelain", "--untracked-files=all"])?,
        "?? packages/app/.agents/notes.md\n"
    );
    Ok(())
}
