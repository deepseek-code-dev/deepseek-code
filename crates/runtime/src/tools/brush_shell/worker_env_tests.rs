use super::*;
use crate::services::background_sessions::INTERNAL_ENV;
use crate::tools::background_shell;

#[tokio::test]
async fn embedded_shells_do_not_inherit_worker_env() {
    // Seed only the fixture process, not the parallel Rust test runner.
    const FIXTURE: &str = "DC_BRUSH_ENV_TEST_FIXTURE";
    if std::env::var_os(FIXTURE).is_none() {
        let test = concat!(
            module_path!(),
            "::embedded_shells_do_not_inherit_worker_env"
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test.split_once("::").unwrap().1, "--nocapture"])
            .env(FIXTURE, "yes")
            .env("DC_SESSION_ID", "parent")
            .envs(INTERNAL_ENV.map(|key| (key, "host-only")))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut script = String::from("test -z \"${DC_SESSION_ID+set}\" || exit 10\n");
    let probe = if cfg!(windows) {
        "cmd.exe /d /c set"
    } else {
        "/usr/bin/printenv"
    };
    for key in INTERNAL_ENV {
        script.push_str(&format!("test -z \"${{{key}+set}}\" || exit 11\n"));
        script.push_str(&format!("{probe} {key} >/dev/null 2>&1 && exit 12\n"));
    }
    let key = INTERNAL_ENV[0];
    script.push_str(&format!(
        "{probe} {FIXTURE} && {key}=explicit {probe} {key}"
    ));
    let timeout = Duration::from_secs(10);
    let foreground = execute(&script, dir.path(), timeout, None).await.unwrap();
    let background = spawn_background_thread(
        script,
        dir.path().to_owned(),
        Some(timeout),
        None,
        (dir.path().join("out"), dir.path().join("err")),
        None,
    )
    .unwrap()
    .rx
    .await
    .unwrap()
    .unwrap();
    for out in [foreground, background] {
        assert_eq!(out.exit_code, 0);
        assert!(out.stdout.contains("yes"));
        assert!(out.stdout.contains("explicit"));
        for key in INTERNAL_ENV {
            assert_eq!(std::env::var(key).unwrap(), "host-only");
        }
    }
    assert_eq!(std::env::var("DC_SESSION_ID").unwrap(), "parent");
}

#[tokio::test]
async fn foreground_and_background_brush_export_only_their_session_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let run = |id: &'static str| {
        let cwd = root.path();
        background_shell::scope(Some((cwd.into(), id.into())), async move {
            let script = if cfg!(windows) {
                "echo $DC_SESSION_ID; cmd.exe /d /c set DC_SESSION_ID"
            } else {
                "echo $DC_SESSION_ID; /usr/bin/printenv DC_SESSION_ID"
            };
            let timeout = Duration::from_secs(10);
            let foreground = execute(script, cwd, timeout, None).await?;
            let background = spawn_background_thread(
                script.into(),
                cwd.into(),
                Some(timeout),
                None,
                (cwd.join(format!("{id}.out")), cwd.join(format!("{id}.err"))),
                None,
            )?
            .rx
            .await??;
            for out in [foreground, background] {
                assert_eq!(out.exit_code, 0, "{}", out.stderr);
                assert_eq!(out.stdout.matches(id).count(), 2, "{}", out.stdout);
            }
            Ok::<_, anyhow::Error>(())
        })
    };
    tokio::try_join!(run("first-session"), run("second-session"))?;
    Ok(())
}

#[tokio::test]
async fn session_id_replaces_inherited_values_without_losing_wsl_paths() {
    let mut cmd = tokio::process::Command::new("wsl");
    cmd.env("DC_SESSION_ID", "stale")
        .env("WSLENV", "TEST_OUTPUT_DIR/p:dc_session_id/p:OTHER");
    background_shell::scope(Some((PathBuf::new(), "own".into())), async {
        background_shell::export_session_id(&mut cmd, true);
    })
    .await;
    let env = |name: &str| {
        cmd.as_std()
            .get_envs()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value?.to_str())
    };
    assert_eq!(env("DC_SESSION_ID"), Some("own"));
    assert_eq!(env("WSLENV"), Some("TEST_OUTPUT_DIR/p:OTHER:DC_SESSION_ID"));
}
