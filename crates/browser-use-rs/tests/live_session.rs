//! Phase C: ownership across processes and the end of a host process.
//!
//! The child role of each test is the same test binary started again with
//! `BROWSER_USE_RS_CHILD` set; it is a no-op otherwise.

use browser_use_rs::session::{self, OpenError, Opener, Paths};
use browser_use_rs::LaunchOptions;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CHILD: &str = "BROWSER_USE_RS_CHILD";

fn paths(dir: &str) -> Paths {
    let dir = std::path::Path::new(dir);
    Paths::new(&dir.join("state"), &dir.join("shots"), "shared-session")
}

fn child(test: &str, role: &str, dir: &std::path::Path) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--include-ignored"])
        .env(CHILD, format!("{role}:{}", dir.display()))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn read_line(child: &mut std::process::Child, prefix: &str) -> String {
    let stdout = child.stdout.as_mut().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        assert!(
            reader.read_line(&mut line).unwrap() > 0,
            "child ended before printing {prefix}"
        );
        if let Some(rest) = line.trim().strip_prefix(prefix) {
            return rest.to_owned();
        }
    }
}

fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// Runs in a child: take the session, report, then wait to be killed.
async fn child_role(role: &str, dir: &str) {
    let paths = paths(dir);
    match session::open(&paths, "shared-session") {
        Err(OpenError::Busy) => println!("RESULT busy"),
        Err(other) => println!("RESULT error {other}"),
        Ok(controller) => {
            if role == "launch" {
                let options = LaunchOptions::discover().unwrap();
                controller
                    .ensure_page(&Opener::Launch(options))
                    .await
                    .unwrap();
                let pid = controller
                    .slot
                    .lock()
                    .await
                    .as_ref()
                    .unwrap()
                    .pid()
                    .unwrap();
                println!("CHROME {pid}");
            }
            println!("RESULT owned");
            tokio::time::sleep(Duration::from_secs(120)).await;
        }
    }
}

#[tokio::test]
#[ignore = "spawns processes; run with --ignored"]
async fn second_process_is_busy_until_the_owner_exits() {
    if let Ok(spec) = std::env::var(CHILD) {
        let (role, dir) = spec.split_once(':').unwrap();
        return child_role(role, dir).await;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut owner = child(
        "second_process_is_busy_until_the_owner_exits",
        "own",
        dir.path(),
    );
    assert_eq!(read_line(&mut owner, "RESULT "), "owned");
    // A second process, and this process too, see Busy while the first holds it.
    let mut second = child(
        "second_process_is_busy_until_the_owner_exits",
        "own",
        dir.path(),
    );
    assert_eq!(read_line(&mut second, "RESULT "), "busy");
    let _ = second.wait();
    assert!(matches!(
        session::open(&paths(dir.path().to_str().unwrap()), "shared-session"),
        Err(OpenError::Busy)
    ));
    // The owner dies without cleaning up: the OS releases its lock, nothing is stale.
    owner.kill().unwrap();
    owner.wait().unwrap();
    let controller = session::open(&paths(dir.path().to_str().unwrap()), "shared-session")
        .expect("lock released by exit");
    assert_eq!(controller.id, session::task_id("shared-session"));
}

#[tokio::test]
#[ignore = "needs a real Chrome and a display"]
async fn live_host_exit_ends_its_chrome_and_a_new_owner_starts_clean() {
    if let Ok(spec) = std::env::var(CHILD) {
        let (role, dir) = spec.split_once(':').unwrap();
        return child_role(role, dir).await;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut host = child(
        "live_host_exit_ends_its_chrome_and_a_new_owner_starts_clean",
        "launch",
        dir.path(),
    );
    let chrome: u32 = read_line(&mut host, "CHROME ").parse().unwrap();
    assert!(alive(chrome));
    let profile = paths(dir.path().to_str().unwrap()).profile;
    assert!(profile.join("DevToolsActivePort").exists());
    // The host is killed with no chance to clean up.
    host.kill().unwrap();
    host.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(chrome) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The zombie entry may stay until its parent (the dead host) is reaped by init.
    let state = std::fs::read_to_string(format!("/proc/{chrome}/stat")).unwrap_or_default();
    assert!(
        !alive(chrome) || state.contains(") Z"),
        "Chrome outlived its host: {state}"
    );
    // A new owner takes over the session, not the old page: the profile is replaced.
    let controller = session::open(&paths(dir.path().to_str().unwrap()), "shared-session").unwrap();
    let marker = profile.join("left-by-old-host");
    std::fs::write(&marker, b"x").unwrap();
    controller
        .ensure_page(&Opener::Launch(LaunchOptions::discover().unwrap()))
        .await
        .unwrap();
    assert!(
        !marker.exists(),
        "the old profile was removed before the new launch"
    );
    let fresh = controller
        .slot
        .lock()
        .await
        .as_ref()
        .unwrap()
        .pid()
        .unwrap();
    assert_ne!(fresh, chrome);
    let page = controller.slot.lock().await.take().unwrap();
    page.close().await;
    assert!(!profile.exists(), "close removes the profile");
}
