use deepseek_code_core::config::ConfigManager;
use std::{path::Path, process::Command};

fn im(data: &Path, args: &[&str], expected_error: Option<&str>) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_dcl"))
        .env("DEEPSEEK_CODE_DATA_DIR", data.join("unused-default"))
        .env("LC_ALL", "C")
        .arg("--data-dir")
        .arg(data)
        .arg("im")
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.success(),
        expected_error.is_none(),
        "{stderr}"
    );
    if let Some(error) = expected_error {
        assert!(stderr.contains(error), "{stderr}");
        assert_eq!(stderr.matches("dcl im run").count(), 1, "{stderr}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("dcl im run"));
        return stderr.into_owned();
    }
    assert!(!stderr.contains("dcl im run"), "{stderr}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn dingtalk_requires_a_complete_app_or_webhook() {
    let dir = tempfile::tempdir().unwrap();
    im(dir.path(), &["login", "dingtalk", "--app-id", "fixture", "--app-secret", " "], Some("--app-secret"));
    assert!(!im(dir.path(), &["status"], None).contains("account_id=fixture"));
    im(dir.path(), &["login", "dingtalk", "--webhook-url", "https://example.invalid/hook"], None);
    assert!(im(dir.path(), &["status"], None).contains("account_id=webhook"));
}

#[test]
fn login_reads_each_channels_secrets_from_its_own_variables() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_dcl"))
            .env("DCL_IM_DINGTALK_APP_SECRET", "ding-env-secret")
            .env("DCL_IM_LARK_APP_SECRET", "lark-env-secret")
            .env("DCL_IM_TELEGRAM_TOKEN", "456:env-token")
            .env("LC_ALL", "C")
            .arg("--data-dir")
            .arg(dir.path())
            .args(["im", "login"])
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["dingtalk", "--app-id", "ding-env"]).status.success());
    assert!(run(&["telegram"]).status.success());
    let state = std::fs::read_to_string(dir.path().join("state/im/state.json")).unwrap();
    assert!(state.contains("ding-env-secret") && state.contains("456:env-token"));
    assert!(!state.contains("lark-env-secret"));
    // Another channel's secret is never used.
    let feishu = run(&["feishu", "--app-id", "cli_fixture"]);
    assert!(String::from_utf8_lossy(&feishu.stderr).contains("--app-secret"));
}

#[test]
fn login_persists_explicit_dingtalk_and_telegram_display_names() {
    let dir = tempfile::tempdir().unwrap();
    im(dir.path(), &["login", "dingtalk", "--app-id", "fixture", "--app-secret", "fixture-secret", "--name", "My Ding"], None);
    im(dir.path(), &["login", "telegram", "--token", "123:fixture", "--robot-code", "bot", "--name", "My Telegram"], None);
    let status = im(dir.path(), &["status"], None);
    assert!(status.contains("My Ding") && status.contains("My Telegram"), "{status}");
}

#[test]
fn successful_login_prints_one_hint_in_the_saved_ui_language() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ConfigManager::new(dir.path().to_owned());
    for (language, hint) in [
        (
            "en",
            "Run `dcl im run` to start listening for messages in this terminal.",
        ),
        ("zh", "运行 `dcl im run` 即可在当前终端开始监听消息。"),
    ] {
        config
            .update_config(|c| c.language = Some(language.into()))
            .unwrap();
        let stdout = im(
            dir.path(),
            &["login", "telegram", "--token", "123:fixture"],
            None,
        );
        assert!(stdout.contains("account_id=123"), "{stdout}");
        assert_eq!(stdout.matches("dcl im run").count(), 1, "{stdout}");
        assert_eq!(stdout.lines().last(), Some(hint));
    }
    let status = im(dir.path(), &["status"], None);
    assert!(status.contains("account_id=123"), "{status}");
    assert!(!status.contains("dcl im run"), "{status}");
}

#[test]
fn failed_login_keeps_the_error_and_explains_which_accounts_can_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ConfigManager::new(dir.path().to_owned());
    for (language, hint) in [("en", "retry login"), ("zh", "请修正错误后重新登录")] {
        config
            .update_config(|c| c.language = Some(language.into()))
            .unwrap();
        let stderr = im(
            dir.path(),
            &["login", "lark", "--app-id", "cli_fixture"],
            Some("--app-secret"),
        );
        assert!(stderr.contains(hint), "{stderr}");
        assert!(!dir.path().join("state/im/state.json").exists());
    }
}

fn one_shot(data: &Path, prompt: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_dcl"))
        .env("DEEPSEEK_CODE_DATA_DIR", data.join("unused-default"))
        .env("LC_ALL", "C")
        .env("ANTHROPIC_API_KEY", "unused")
        .arg("--data-dir")
        .arg(data)
        .args(["-p", prompt])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn im_slash_command_lists_status_and_guides_without_a_model() {
    let dir = tempfile::tempdir().unwrap();
    let overview = one_shot(dir.path(), "/im");
    let stdout = String::from_utf8_lossy(&overview.stdout);
    assert!(overview.status.success(), "{}", String::from_utf8_lossy(&overview.stderr));
    for id in ["wechat", "feishu", "lark", "dingtalk", "telegram", "slack", "discord", "qq"] {
        assert!(stdout.contains(&format!("  {id}: not configured")), "{stdout}");
        assert!(stdout.contains(&format!("/im {id}")), "{stdout}");
    }
    for (prompt, needle) in [
        ("/im slack", "DCL_IM_SLACK_APP_TOKEN"),
        ("/im discord", "Message Content Intent"),
        ("/im qq", "dcl im login qq"),
        ("/im tg", "dcl im login telegram"),
        ("/im slack manifest", "files:write"),
    ] {
        let output = one_shot(dir.path(), prompt);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains(needle), "{prompt}: {stdout}");
        if prompt == "/im slack manifest" {
            assert!(stdout.contains("socket_mode_enabled: true"));
        }
        if prompt == "/im discord" {
            for note in ["discord-voice", "274879056896", "dcl voice-config local", "@bot join", "@bot leave"] {
                assert!(stdout.contains(note), "{stdout}");
            }
        }
        if prompt == "/im qq" {
            assert!(stdout.contains("DCL_IM_QQ_APP_SECRET") && stdout.contains("200 MiB"));
        }
    }
    let unknown = one_shot(dir.path(), "/im matrix");
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("Usage: /im"));
    assert!(!dir.path().join("state/im/state.json").exists(), "/im only reads state");
}

#[test]
fn discord_login_rejects_credential_flags_and_empty_input_offline() {
    let dir = tempfile::tempdir().unwrap();
    im(dir.path(), &["login", "discord", "--token", ""], Some("hidden prompt"));
    im(dir.path(), &["login", "discord"], Some("Invalid Discord Bot Token"));
    assert!(!dir.path().join("state/im/state.json").exists());
}

#[test]
fn allow_shows_adds_and_removes_senders() {
    let dir = tempfile::tempdir().unwrap();
    assert!(im(dir.path(), &["allow", "discord"], None).contains("everyone"));
    assert!(!dir.path().join("state/im/state.json").exists());
    im(dir.path(), &["allow", "discord", "11", "22", "11"], None);
    assert_eq!(im(dir.path(), &["allow", "discord"], None).trim(), "discord: 11, 22");
    im(dir.path(), &["allow", "discord", "--remove", "11"], None);
    let state = std::fs::read_to_string(dir.path().join("state/im/state.json")).unwrap();
    let state: serde_json::Value = serde_json::from_str(&state).unwrap();
    assert_eq!(state["settings"]["allowed_senders"]["discord"], serde_json::json!(["22"]));
    let refused = Command::new(env!("CARGO_BIN_EXE_dcl"))
        .arg("--data-dir")
        .arg(dir.path())
        .args(["im", "allow", "discord", "my-name"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("Invalid discord sender ID"));
}
