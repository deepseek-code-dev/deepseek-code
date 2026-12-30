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
fn reused_parent_keeps_sessions_with_verified_child_and_gets_fresh_memory() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let parent = root.path().join("work");
    let old = parent.join("repo");
    let moved = old.join("repo");
    fs::create_dir_all(old.join("src"))?;
    let original = db.open_workspace(&old)?;
    let ancestor = db.open_workspace(&parent)?;
    let id = Uuid::new_v4().to_string();
    let session = db.create_code_session(&old.join("src"), "model", "provider", &id)?;
    let memory = db
        .data_dir()
        .join("data/memory/projects")
        .join(&original.id);
    fs::create_dir_all(&memory)?;
    fs::write(memory.join("MEMORY.md"), "original notes")?;
    fs::rename(&old, parent.join("tmp"))?;
    fs::create_dir(&old)?;
    fs::rename(parent.join("tmp"), &moved)?;
    let fresh = Uuid::new_v4().to_string();
    assert!(db.create_code_session(&old, "m", "p", &fresh).is_err());
    assert!(db.resume_code(&id).is_err());
    let new = db.create_interactive_code_session_with_recovery(&old, "m", "p", &fresh, |plan| {
        assert_eq!(plan.old_path(), dunce::canonicalize(&old)?);
        assert_eq!(plan.moved_path(), dunce::canonicalize(&moved)?);
        assert!(plan.can_create_new_project());
        assert!(!marker(&old).exists());
        Ok(RecoveryTarget::NewProject)
    })?;
    let separate = db.trusted_workspace(&old)?.unwrap();
    assert_ne!(separate.id, original.id);
    assert_ne!(separate.id, ancestor.id);
    assert_eq!(
        new.code_selection()?.0.project_id,
        Some(separate.id.clone())
    );
    assert_eq!(db.resume_code(&id)?.1.project_id, Some(original.id.clone()));
    assert_eq!(
        session.workspace()?.canonicalize()?,
        moved.join("src").canonicalize()?
    );
    assert_eq!(db.trusted_workspace(&moved)?.unwrap().id, original.id);
    assert_eq!(
        fs::read_to_string(memory.join("MEMORY.md"))?,
        "original notes"
    );
    assert_eq!(db.open_workspace(&old)?.id, separate.id);
    assert_eq!(db.projects()?.len(), 3);
    Ok(())
}

#[test]
fn reused_parent_can_open_only_the_original_without_registering_the_parent() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let old = root.path().join("repo");
    let moved = old.join("child");
    fs::create_dir_all(old.join("src"))?;
    let original = db.open_workspace(&old)?;
    let prior = Uuid::new_v4().to_string();
    db.create_code_session(&old.join("src"), "m", "p", &prior)?;
    fs::rename(&old, root.path().join("tmp"))?;
    fs::create_dir(&old)?;
    fs::rename(root.path().join("tmp"), &moved)?;

    let id = Uuid::new_v4().to_string();
    let session =
        db.create_interactive_code_session_with_recovery(&old, "m", "p", &id, |plan| {
            assert!(plan.can_create_new_project());
            Ok(RecoveryTarget::Original)
        })?;
    assert_eq!(
        session.code_selection()?.0.project_id,
        Some(original.id.clone())
    );
    assert_eq!(session.workspace()?.canonicalize()?, moved.canonicalize()?);
    let (prior, row) = db.resume_code(&prior)?;
    assert_eq!(row.project_id, Some(original.id));
    assert_eq!(
        prior.workspace()?.canonicalize()?,
        moved.join("src").canonicalize()?
    );
    assert_eq!(db.projects()?.len(), 1);
    assert!(db.trusted_workspace(&old)?.is_none());
    assert!(!marker(&old).exists());
    Ok(())
}

#[test]
fn reused_path_direct_move_requires_confirmation_and_leaves_replacement_alone() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let old = root.path().join("repo");
    let moved = root.path().join("renamed 项目");
    fs::create_dir(&old)?;
    let original = db.open_workspace(&old)?;
    fs::rename(&old, &moved)?;
    fs::create_dir(&old)?;
    let id = Uuid::new_v4().to_string();
    assert!(db.create_code_session(&moved, "m", "p", &id).is_err());
    let cancelled = db.create_interactive_code_session_with_recovery(&moved, "m", "p", &id, |_| {
        anyhow::bail!("declined")
    });
    assert_eq!(cancelled.err().unwrap().to_string(), "declined");
    let invalid = db.create_interactive_code_session_with_recovery(&moved, "m", "p", &id, |_| {
        Ok(RecoveryTarget::NewProject)
    });
    assert!(invalid.is_err());
    assert_eq!(db.projects()?[0].workspace_path, original.workspace_path);
    let session =
        db.create_interactive_code_session_with_recovery(&moved, "m", "p", &id, |plan| {
            assert!(!plan.can_create_new_project());
            Ok(RecoveryTarget::Original)
        })?;
    assert_eq!(session.code_selection()?.0.project_id, Some(original.id));
    assert!(!marker(&old).exists());
    assert!(db.trusted_workspace(&old)?.is_none());
    Ok(())
}

#[test]
fn reused_path_rejects_copies_links_and_swaps_during_confirmation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let old = root.path().join("repo");
    let backup = root.path().join("backup");
    let moved = old.join("moved");
    fs::create_dir(&old)?;
    let project = db.open_workspace(&old)?;
    fs::rename(&old, &backup)?;
    fs::create_dir_all(old.join("copy").join(DIR))?;
    fs::copy(marker(&backup), marker(&old.join("copy")))?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&backup, old.join("link"))?;
    let id = Uuid::new_v4().to_string();
    assert!(db
        .create_interactive_code_session_with_recovery(&old, "m", "p", &id, |_| {
            panic!("a copied marker or a symlink is not the original directory")
        })
        .is_err());
    fs::rename(&backup, &moved)?;
    let changed = db.create_interactive_code_session_with_recovery(&old, "m", "p", &id, |_| {
        fs::rename(&moved, &backup)?;
        fs::rename(old.join("copy"), &moved)?;
        Ok(RecoveryTarget::Original)
    });
    assert!(format!("{:#}", changed.err().unwrap()).contains("Cannot verify the project move"));
    assert_eq!(db.projects()?[0].workspace_path, project.workspace_path);
    assert!(!marker(&old).exists());
    Ok(())
}

#[test]
fn reused_path_retries_after_the_create_intent_rolls_back() -> Result<()> {
    use crate::db::session_store::Phase;
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let old = root.path().join("repo");
    let moved = old.join("child");
    let backup = root.path().join("backup");
    fs::create_dir(&old)?;
    let project = db.open_workspace(&old)?;
    fs::rename(&old, &backup)?;
    fs::create_dir(&old)?;
    fs::rename(&backup, &moved)?;
    let id = Uuid::new_v4().to_string();
    let interrupted = db.with_fault_hook(|phase| {
        ensure!(phase != Phase::BeforeCreateIntentCommit, "stop before commit");
        Ok(())
    });
    let result =
        interrupted.create_interactive_code_session_with_recovery(&old, "m", "p", &id, |_| {
            Ok(RecoveryTarget::NewProject)
        });
    assert!(format!("{:#}", result.err().unwrap()).contains("stop before commit"));
    assert_eq!(db.projects()?[0].workspace_path, project.workspace_path);
    let orphan = fs::read(marker(&old))?;
    db.create_interactive_code_session_with_recovery(&old, "m", "p", &id, |_| {
        Ok(RecoveryTarget::NewProject)
    })?;
    assert_eq!(fs::read(marker(&old))?, orphan);
    assert_eq!(db.trusted_workspace(&moved)?.unwrap().id, project.id);
    assert_ne!(db.trusted_workspace(&old)?.unwrap().id, project.id);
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
fn shared_secondary_error_lists_primary_choices_and_limits_the_list() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Stores::open(&root.path().join("data"))?;
    let shared = root.path().join("shared folder");
    let child = shared.join("src");
    fs::create_dir_all(&child)?;
    let mut choices = Vec::new();
    for i in 1..=6 {
        let primary = root.path().join(format!("root-{i}"));
        fs::create_dir(&primary)?;
        let project = db.open_workspace(&primary)?;
        let paths = normalize_folders(&[
            primary.to_str().unwrap().to_owned(),
            shared.to_str().unwrap().to_owned(),
        ])?;
        let name = format!("Project {i}");
        choices.push(format!("{name}: {}", paths[0]));
        db.edit_project(
            &project.id,
            &ProjectEdit {
                name: Some(name),
                folders: Some(paths.clone()),
                ..Default::default()
            },
        )?;
        if i == 2 {
            // Untrusted secondary folders don't make the selection ambiguous.
            assert_eq!(db.open_workspace(&child)?.name, "Project 1");
        }
        db.trust_project(&project.id, &paths)?;
        if i == 2 || i == 6 {
            // Match the CLI diagnostic, including the database operation context.
            let error = format!("{:#}", db.open_workspace(&child).unwrap_err());
            assert!(
                error.lines().next().unwrap().ends_with(&paths[1]),
                "{error}"
            );
            for (index, choice) in choices.iter().enumerate() {
                assert_eq!(error.contains(choice), index < 5, "{error}");
            }
            assert_eq!(error.contains("omitted"), i > 5);
            assert!(error.contains("dcl -C <primary folder>"));
            assert!(error.contains("isn't shared"));
            assert!(error.contains("/project and open Directories"));
            assert_eq!(db.open_workspace(&primary)?.id, project.id);
        }
    }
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
