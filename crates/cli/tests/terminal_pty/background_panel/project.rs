use super::*;
use deepseek_code_core::db::session_store::{ProjectEdit, Projects, Stores};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reused_path_yolo_defaults_to_exit_then_recovers_separate_projects() {
    recover_reused_path(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reused_path_yolo_can_update_only_the_original_project_path() {
    recover_reused_path(true).await;
}

async fn recover_reused_path(original_only: bool) {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let old = temp.path().join("repo");
    let moved = old.join("repo");
    let staging = temp.path().join("staging");
    std::fs::create_dir(&old).unwrap();
    write_provider(&data, "http://127.0.0.1:1");
    let stores = Stores::open(&data).unwrap();
    let original = stores.open_workspace(&old).unwrap();
    std::fs::rename(&old, &staging).unwrap();
    std::fs::create_dir(&old).unwrap();
    std::fs::rename(&staging, &moved).unwrap();
    deepseek_code_core::data_layout::write_config_file(
        data.join("config/startup-prompts.json"),
        json!({"trusted_folders":[old],"full_access_accepted":true,"bypass_accepted":true})
            .to_string(),
    )
    .unwrap();
    let start = |dir: &Path| {
        let mut command = Terminal::command_with_permission(
            CommandBuilder::new(env!("CARGO_BIN_EXE_dcl")),
            dir,
            &data,
            &temp.path().join("coord"),
            true,
            false,
            "bypass",
        );
        command.arg("--yolo");
        Terminal::spawn(command)
    };
    let mut cancel = start(if original_only { &moved } else { &old });
    if original_only {
        let rows = screen(&mut cancel, "reconnect from the original", |rows| {
            rows.windows(5).any(|s| {
                s[0].trim().is_empty()
                    && s[1].trim() == "❯ No, exit"
                    && s[2].contains("Reconnect the original project here")
                    && s[3].trim().is_empty()
                    && s[4].contains("Enter to confirm")
            })
        })
        .await;
        assert!(!rows.join("\n").contains("as a new project"));
        cancel.send(b"\x1b");
    } else {
        cancel.wait_output(b"No, exit", true).await;
        cancel.send(b"\r");
    }
    assert!(!cancel.wait_exit_for(READY_TIMEOUT).await.success());
    assert_eq!(
        stores.projects().unwrap()[0].workspace_path,
        original.workspace_path
    );
    assert!(!old.join(".agents/deepseek-code.local.json").exists());

    let mut tty = start(&old);
    screen(&mut tty, "recovery choices with blank lines", |rows| {
        let text = rows.join("\n");
        text.contains("Project directory was replaced")
            && text.contains(moved.to_str().unwrap())
            && rows.windows(7).any(|s| {
                s[0].contains("no history")
                    && s[1].trim().is_empty()
                    && s[2].trim() == "❯ No, exit"
                    && s[3].contains("as a new project")
                    && s[4].contains("Update the original project's path")
                    && s[5].trim().is_empty()
                    && s[6].trim() == "Enter to confirm · Esc to cancel"
            })
    })
    .await;
    if original_only {
        tty.send(b"\x1b[B");
    }
    tty.send(b"\x1b[B\r");
    screen(&mut tty, "ready after recovery", |rows| {
        rows.iter().any(|s| s.trim() == "❯")
    })
    .await;
    assert_eq!(
        stores.trusted_workspace(&moved).unwrap().unwrap().id,
        original.id
    );
    let (expected_id, expected_path) = if original_only {
        assert_eq!(stores.projects().unwrap().len(), 1);
        assert!(!old.join(".agents/deepseek-code.local.json").exists());
        (original.id, moved)
    } else {
        let separate = stores.trusted_workspace(&old).unwrap().unwrap();
        assert_ne!(separate.id, original.id);
        (separate.id, old)
    };
    submit_idle(&mut tty, "/project").await;
    screen(&mut tty, "selected project and path", |rows| {
        rows.join("\n").contains(&expected_id)
            && rows.iter().any(|row| {
                row.trim().starts_with("Workspace")
                    && row.trim().ends_with(expected_path.to_str().unwrap())
            })
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_panel_removes_missing_directory_only_after_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    let missing = temp.path().join("gone");
    let extra = temp.path().join("keep");
    for dir in [&work, &missing, &extra] {
        std::fs::create_dir(dir).unwrap();
    }
    write_provider(&data, "http://127.0.0.1:1");
    let stores = Stores::open(&data).unwrap();
    let project = stores.open_workspace(&work).unwrap();
    let folders = [&work, &missing, &extra].map(|p| p.to_string_lossy().into_owned());
    stores
        .edit_project(
            &project.id,
            &ProjectEdit {
                folders: Some(folders.to_vec()),
                ..Default::default()
            },
        )
        .unwrap();
    stores.trust_project(&project.id, &folders).unwrap();
    std::fs::remove_dir(&missing).unwrap();
    let mut tty = launch(&temp, &work, &data, 120);
    screen(&mut tty, "prompt", |rows| {
        rows.iter().any(|s| s.trim() == "❯")
    })
    .await;
    submit_idle(&mut tty, "/project").await;
    screen(&mut tty, "project overview", |rows| {
        rows.windows(2)
            .any(|pair| pair[0].trim().starts_with('─') && pair[1].trim().starts_with("[Overview]"))
            && rows.windows(3).any(|group| {
                group[0].trim().starts_with("Missing")
                    && group[1].trim().is_empty()
                    && group[2].trim().starts_with("Tab switch")
            })
    })
    .await;
    tty.send(b"\t");
    screen(&mut tty, "missing saved path", |rows| {
        rows.iter()
            .any(|s| s.contains("[Missing]") && s.contains("/gone"))
    })
    .await;
    tty.send(b"d");
    screen(&mut tty, "protected primary", |rows| {
        rows.join("\n").contains("Cannot remove the primary")
    })
    .await;
    tty.send(b"\x1b[Bd");
    screen(&mut tty, "confirm", |rows| {
        rows.join("\n").contains("Remove project binding?")
    })
    .await;
    tty.send(b"\x1b");
    screen(&mut tty, "cancel", |rows| {
        rows.join("\n").contains("> [Missing]")
    })
    .await;
    assert_eq!(stores.projects().unwrap()[0].folders.len(), 3);
    tty.send(b"d");
    screen(&mut tty, "confirm after cancel", |rows| {
        rows.join("\n").contains("Remove project binding?")
    })
    .await;
    tty.send(b"\r");
    screen(&mut tty, "removed", |rows| {
        rows.join("\n").contains("Directory settings updated")
            && !rows.join("\n").contains("[Missing]")
    })
    .await;
    tty.send(b"\x1b");
    screen(&mut tty, "return to editor", |rows| {
        rows.iter().any(|s| s.trim() == "❯")
    })
    .await;
    let saved = stores.trusted_project(&project.id).unwrap();
    assert_eq!(
        saved.folders.iter().map(|f| &f.path).collect::<Vec<_>>(),
        [&folders[0], &folders[2]]
    );
    assert!(extra.is_dir());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_panel_session_add_and_remove_never_edit_project_roots() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let work = temp.path().join("workspace");
    let local = temp.path().join("session only");
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir(&local).unwrap();
    write_provider(&data, "http://127.0.0.1:1");
    let stores = Stores::open(&data).unwrap();
    let project = stores.open_workspace(&work).unwrap();
    let mut tty = launch(&temp, &work, &data, 120);
    screen(&mut tty, "prompt", |rows| {
        rows.iter().any(|s| s.trim() == "❯")
    })
    .await;
    submit_idle(&mut tty, "/project").await;
    for tab in ["[Overview]", "[Directories]", "[Session]"] {
        screen(&mut tty, tab, |rows| rows.join("\n").contains(tab)).await;
        if tab != "[Session]" {
            tty.send(b"\t");
        }
    }
    tty.send(b"a");
    screen(&mut tty, "path entry", |rows| {
        rows.join("\n").contains("Directory path")
    })
    .await;
    tty.send(b"\x1b[200~../session only\x1b[201~");
    screen(&mut tty, "pasted path", |rows| {
        rows.join("\n").contains("../session only")
    })
    .await;
    tty.send(b"\r");
    screen(&mut tty, "session consent", |rows| {
        let text = rows.join("\n");
        text.contains("for this session only?") && text.contains(local.to_str().unwrap())
    })
    .await;
    tty.send(b"\r");
    screen(&mut tty, "session binding", |rows| {
        rows.iter()
            .any(|s| s.contains("[Session]") && s.contains("/session only"))
    })
    .await;
    assert_eq!(
        stores.trusted_project(&project.id).unwrap().folders.len(),
        1
    );
    tty.send(b"\x1b[Bd");
    screen(&mut tty, "remove session binding", |rows| {
        rows.join("\n").contains("Remove session binding?")
    })
    .await;
    tty.send(b"\r");
    screen(&mut tty, "removed only from session", |rows| {
        let text = rows.join("\n");
        text.contains("Directory settings updated") && !text.contains("/session only")
    })
    .await;
    assert_eq!(
        stores.trusted_project(&project.id).unwrap().folders.len(),
        1
    );
    assert!(local.is_dir());
}
