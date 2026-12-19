use super::*;
use crate::replaced_executable::{inode, install};
use deepseek_code_core::services::{background_sessions as jobs, session_worker};

#[tokio::test]
async fn worker_after_update() {
    run(true).await;
}

#[tokio::test]
async fn background_after_update() {
    run(false).await;
}

#[tokio::test]
async fn restart_continue_replaces_only_a_different_loaded_build() {
    let replies = ["BEFORE_UPDATE", "AFTER_UPDATE", "AFTER_REINSTALL"];
    let model = MockModel::new(replies.to_vec());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .with_state(model.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let data = root.path().join("data");
    std::fs::create_dir(&workspace).unwrap();
    write_fixture_config(&data, &workspace, &endpoint);
    let exe = install(root.path());
    // Distinguish the initial image without changing the version or ELF program.
    // Only a dedicated child opens the fixture for writing (avoid ETXTBSY).
    assert!(std::process::Command::new("/bin/sh")
        .args(["-c", "printf old >> \"$1\"", "old-image"])
        .arg(&exe)
        .status()
        .unwrap()
        .success());
    let mut pty = PtySession::spawn_from(&exe, &workspace, &data, &[]);
    let budget = Duration::from_secs(40);
    pty.wait_for(
        budget,
        "prompt",
        |rows| rows[ROWS as usize - 3].contains('❯'),
        |_| {},
    )
    .await;
    let mut session = None;
    let mut previous = [0; 2];
    for (step, reply) in replies.into_iter().enumerate() {
        if step == 0 {
            submit(&mut pty, "check worker").await;
        } else {
            install(root.path());
            submit(&mut pty, "/restart --continue").await;
        }
        let rows = pty
            .wait_for(
                budget,
                "one request after restart",
                |rows| {
                    model.requests.load(Ordering::SeqCst) > step
                        || rows
                            .iter()
                            .any(|r| r.contains("Worker upgrade not confirmed"))
                },
                |_| {},
            )
            .await;
        assert_eq!(
            model.requests.load(Ordering::SeqCst),
            step + 1,
            "{}",
            format_screen(&rows)
        );
        let job = jobs::list(&data, None)
            .unwrap()
            .into_iter()
            .find(|j| j.foreground && j.finished_ms.is_none())
            .unwrap();
        assert_eq!(
            session.get_or_insert(job.session_id.clone()),
            &job.session_id
        );
        let pids = [job.supervisor_pid.unwrap(), job.child_pid.unwrap()];
        let images = pids.map(|pid| inode(format!("/proc/{pid}/exe")));
        if step == 2 {
            assert_eq!(
                pids, previous,
                "identical reinstall must preserve the worker"
            );
            assert_ne!(images[0], inode(&exe));
        } else {
            assert_eq!(images, [inode(&exe); 2]);
            if step == 1 {
                for pid in previous {
                    assert!(!Path::new(&format!("/proc/{pid}")).exists());
                }
            }
        }
        previous = pids;
        model.release.notify_one();
        pty.wait_for(
            budget,
            "completed turn",
            |rows| {
                // The resumed transcript also contains earlier done lines. Input
                // during the live turn is queued as a prompt, not a command.
                rows.iter()
                    .skip_while(|r| !r.contains(reply))
                    .any(|r| r.contains("· done"))
                    && rows[ROWS as usize - 3].contains('❯')
                    && jobs::get(&data, &job.id).unwrap().finished_ms.is_some()
            },
            |_| {},
        )
        .await;
    }
    submit(&mut pty, "/exit").await;
    tokio::time::timeout(Duration::from_secs(12), async {
        while pty.child.try_wait().unwrap().is_none() {
            pty.pump_with(|_| {});
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("exit timed out:\n{}", format_screen(&pty.screen_rows())));
    assert_eq!(model.requests.load(Ordering::SeqCst), replies.len());
    server.abort();
}

async fn run(foreground: bool) {
    let model = MockModel::new(vec!["A1_TASK_RESULT"]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .with_state(model.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let data = root.path().join("data");
    std::fs::create_dir(&workspace).unwrap();
    write_fixture_config(&data, &workspace, &endpoint);
    let exe = install(root.path());
    let original = inode(&exe);
    let mut pty = PtySession::spawn_from(&exe, &workspace, &data, &[]);
    let budget = Duration::from_secs(30);
    pty.wait_for(
        budget,
        "prompt",
        |rows| rows[ROWS as usize - 3].contains('❯'),
        |_| {},
    )
    .await;
    install(root.path());
    assert_ne!(inode(&exe), original);
    let draft = if foreground {
        "A1 worker"
    } else {
        "/background A1 job"
    };
    submit(&mut pty, draft).await;
    let rows = pty
        .wait_for(
            budget,
            "model request",
            |rows| {
                model.requests.load(Ordering::SeqCst) != 0
                    || rows.iter().any(|row| row.contains("Error:"))
            },
            |_| {},
        )
        .await;
    assert_eq!(
        model.requests.load(Ordering::SeqCst),
        1,
        "{}",
        format_screen(&rows)
    );
    let job = jobs::list(&data, None)
        .unwrap()
        .into_iter()
        .find(|j| j.foreground == foreground)
        .unwrap();
    let pids = [job.supervisor_pid.unwrap(), job.child_pid.unwrap()];
    let images = pids.map(|pid| inode(format!("/proc/{pid}/exe")));
    model.release.notify_one();
    pty.wait_for(
        budget,
        "completed task",
        |rows| {
            jobs::get(&data, &job.id).unwrap().finished_ms.is_some()
                && (!foreground
                    || (rows.iter().any(|row| row.contains("A1_TASK_RESULT"))
                        && rows.iter().any(|row| row.contains("· done"))
                        && !rows.iter().any(|row| row.contains("… ("))))
        },
        |_| {},
    )
    .await;
    let saved = if foreground {
        session_worker::current(&data, &job.session_id)
            .unwrap()
            .unwrap()
            .executable
    } else {
        let path = deepseek_code_core::services::background_sessions::directory(&data, &job.id).unwrap()
            .join("launch.json");
        let launch: jobs::Launch = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        launch.executable
    };
    submit(&mut pty, "/exit").await;
    tokio::time::timeout(budget, async {
        while pty.child.try_wait().unwrap().is_none() {
            pty.pump_with(|_| {});
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("exit timed out:\n{}", format_screen(&pty.screen_rows())));
    server.abort();
    assert_eq!(jobs::get(&data, &job.id).unwrap().status, "completed");
    if !foreground {
        assert!(jobs::output(&data, &job.id)
            .unwrap()
            .0
            .contains("A1_TASK_RESULT"));
    }
    assert_eq!(saved, exe, "records need the durable installation path");
    assert_eq!(
        images, [original; 2],
        "both private roles must match the frontend"
    );
}

// Sending a whole line including Enter in one write can be recognized as a paste.
async fn submit(pty: &mut PtySession, draft: &str) {
    pty.send(format!("\x1b[200~{draft}\x1b[201~").as_bytes());
    let rendered = format!("❯ {draft}");
    pty.wait_for(
        Duration::from_secs(10),
        "draft",
        |rows| rows[ROWS as usize - 3].trim() == rendered,
        |_| {},
    )
    .await;
    pty.send(b"\r");
}
