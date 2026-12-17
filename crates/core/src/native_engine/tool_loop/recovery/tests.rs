use super::*;
use crate::permissions::PermissionMode;

#[test]
fn only_real_commands_targeting_shared_browser_are_protected() {
    for command in [
        "pwd; dsb server restart --force",
        "sudo -n /bin/dsb --no-record server --when-idle stop",
        "dsb server wipe-profile --yes",
        "dsb close --close-browser",
        "systemctl --user restart dsb.service",
        r#"curl 'http://localhost/playwright/command' -d '{"method":"shutdown"}'"#,
    ] {
        assert!(manages_shared_browser(command), "{command}");
    }
    for command in [
        "dsb server status",
        "dsb close",
        "dsb start",
        "rg 'dsb server restart'",
        "echo dsb server restart",
        "true # dsb server stop",
        "systemctl restart unrelated",
    ] {
        assert!(!manages_shared_browser(command), "{command}");
    }
}

#[test]
fn failures_are_keyed_by_action_and_reserve_the_last_retry() {
    let mut state = Recovery::default();
    let args = json!({"command":"false"});
    let retry = json!({"command":"false", "description":"another attempt"});
    let err = Err(anyhow!("VAULT_LOCKED: fake payload"));
    assert!(state.observe("Bash", &args, "cwd", &err).is_none());
    assert!(!state.has_feedback());
    assert!(state.guard("Bash", &retry, "cwd").is_none());
    assert_eq!(state.guard("Bash", &retry, "cwd"), Some(Fault::Repeated));
    state.observe("Bash", &retry, "cwd", &err);
    assert_eq!(state.guard("Bash", &args, "cwd"), Some(Fault::Repeated));
    assert_eq!(state.pending, BTreeSet::from([Fault::Repeated]));
    assert!(state.guard("Bash", &args, "other").is_none());
    assert!(state
        .guard("Bash", &json!({"command":"true"}), "cwd")
        .is_none());
    let ok = Ok(json!({"success":true}));
    state.observe("Read", &json!({}), "cwd", &ok);
    state.observe("Edit", &json!({}), "cwd", &err);
    assert_eq!(state.guard("Bash", &args, "cwd"), Some(Fault::Repeated));
    state.observe("Edit", &json!({}), "cwd", &ok);
    assert!(state.guard("Bash", &args, "cwd").is_none());
}

#[tokio::test]
async fn unknown_outcome_requires_a_real_read_before_any_more_actions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    manager.set_mode(PermissionMode::BypassPermissions);
    let (backend, calls) = crate::tools::browser::tests::mock().await;
    ex = ex.with_browser(Some(backend));
    for code in [
        "await browserUse.shutdown()",
        "return browserUse.run('shutdown', {})",
        "const r = await browserUse.close({closeBrowser: true})",
    ] {
        let (_, output, failed) = ex
            .execute_tool_call("Browser", &json!({"code":code}), "stop")
            .await;
        assert!(
            failed && output.contains("PROTECTED_BROWSER_SERVICE"),
            "{output}"
        );
    }
    assert!(calls.lock().unwrap().is_empty());
    assert!(!closes_shared_browser(
        "await browserUse.close({closeBrowser:false})"
    ));
    assert!(!closes_shared_browser("return 'browserUse.shutdown()'"));
    let busy = json!({"code":"busy", "ensure_page":false});
    let (_, text, failed) = ex.execute_tool_call("Browser", &busy, "busy").await;
    assert!(failed && text.contains("BROWSER_BUSY"), "{text}");
    let script = json!({"code":"throw Error('oops')", "ensure_page":false});
    let (_, text, failed) = ex.execute_tool_call("Browser", &script, "uncertain").await;
    assert!(failed && text.contains("OUTCOME_UNKNOWN"), "{text}");
    let n = calls.lock().unwrap().len();
    let write = json!({"code":"return 42", "state":true, "ensure_page":false});
    for input in [&script, &write] {
        let (_, text, failed) = ex.execute_tool_call("Browser", input, "repeat").await;
        assert!(failed && text.contains("not executed"), "{text}");
    }
    assert_eq!(calls.lock().unwrap().len(), n);
    let inspect =
        json!({"code":"return await page.evaluate(() => location.origin)", "ensure_page":false});
    assert!(Fault::OutcomeUnknown
        .guidance()
        .contains(&inspect.to_string()));
    let mut snapshot = inspect.clone();
    snapshot["state"] = json!(true);
    assert!(ex.execute_tool_call("Browser", &snapshot, "unsafe").await.2);
    assert!(!ex.execute_tool_call("Browser", &inspect, "inspect").await.2);
    assert!(!ex.execute_tool_call("Browser", &write, "after").await.2);
    assert_eq!(calls.lock().unwrap().len(), n + 2);
    Ok(())
}

#[tokio::test]
async fn blocked_actions_do_not_run_and_merge_once_without_untrusted_text() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    manager.set_mode(PermissionMode::BypassPermissions);
    let stop = json!({"command":"echo injection > ran; /nonexistent/dsb server restart --force", "shell":"bash"});
    let lookup = json!({"command":"dc-vault list fixture --json", "shell":"brush"});
    for (input, expected) in [
        (&lookup, "VAULT_CONTEXT_UNAVAILABLE"),
        (&stop, "PROTECTED_BROWSER_SERVICE"),
        (&stop, "PROTECTED_BROWSER_SERVICE"),
    ] {
        let (_, output, failed) = ex.execute_tool_call("Bash", input, expected).await;
        assert!(failed && output.contains(expected), "{output}");
        assert!(!output.contains("<system-reminder>"));
    }
    assert!(!dir.path().join("ran").exists());
    let hint = ex.recovery_reminder(1, &[], &[])?.unwrap();
    assert_eq!(hint.matches("<system-reminder>").count(), 1);
    assert_eq!(hint.matches("shared Browser service").count(), 1);
    assert!(hint.find("shared Browser service").unwrap() < hint.find("/vault").unwrap());
    assert!(!hint.contains("injection"));
    assert!(ex.execute_tool_call("Bash", &stop, "again").await.2);
    assert!(ex.recovery_reminder(2, &[], &[])?.is_none());
    assert!(ex.execute_tool_call("Bash", &stop, "again2").await.2);
    assert!(ex.recovery_reminder(3, &[], &[]).is_err());
    Ok(())
}

#[tokio::test]
async fn vault_status_with_access_reports_locked_without_a_recovery_notice() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    manager.set_mode(PermissionMode::BypassPermissions);
    let db = Arc::new(crate::db::session_store::Stores::open(dir.path())?);
    let mut ex = ex.with_goal_state(db);
    // Exercise embedded Brush; this test host has no `dcl brush` role.
    ex.search_config_path = None;
    ex.vault_frontend = true;
    let vault = deepseek_code_vault::Vault::open(dir.path())?;
    vault.initialize(Some("mock passphrase"))?;
    vault.lock();
    let input = json!({"command":"dc-vault status --json","shell":"brush"});
    let (_, output, failed) = ex.execute_tool_call("Bash", &input, "status").await;
    assert!(!failed, "{output}");
    let result: Value = serde_json::from_str(&output)?;
    assert_eq!(
        result["stdout"].as_str().unwrap().trim(),
        r#"{"state":"locked"}"#
    );
    assert!(ex.recovery_reminder(1, &[], &[])?.is_none());
    Ok(())
}

#[test]
fn routing_uses_real_access_and_does_not_reload_or_invent_an_input() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    manager.set_mode(PermissionMode::BypassPermissions);
    ex.messages =
        vec![json!({"origin":"task_notification","role":"user","content":"SSH 连接服务器"})];
    assert!(ex.task_route(0, &[]).is_none());
    ex.messages[0]["origin"] = json!("typed");
    assert_eq!(ex.task_route(0, &[]), Some(Route::Ssh));
    assert!(ex.task_route(1, &[]).is_none());
    assert!(ex.route_hint(Route::Ssh, &[]).is_none());
    ex.loaded_tools.insert("SSH".into());
    let tools = ex.tool_definitions()?;
    assert!(!ex
        .route_hint(Route::Ssh, &tools)
        .unwrap()
        .contains("ToolLoad"));
    ex.allowed_tools = Some(vec!["Bash".into()]);
    assert!(ex.route_hint(Route::Ssh, &tools).is_none());
    Ok(())
}
