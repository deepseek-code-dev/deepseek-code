use super::*;
use crate::permissions::PermissionMode;

#[test]
fn only_real_commands_targeting_shared_browser_are_protected() {
    for command in [
        "pwd; dsb server restart --force",
        "sudo -n /bin/dsb --no-record server --when-idle stop",
        "dsb server wipe-profile --yes",
        "dsb server restart --help; dsb server restart",
        "dsb server restart -- --help",
        "dsb server restart $(echo --help)",
        "dsb server restart `tool --help`",
        "systemctl --user restart dsb.service",
        r#"curl 'http://localhost/playwright/command' -d '{"method":"shutdown"}'"#,
    ] {
        assert!(manages_shared_browser(command), "{command}");
    }
    for command in [
        "dsb server status",
        "dsb server restart --help",
        "dsb server status; dsb server stop -h 2>&1 | head; dsb close --help",
        "dsb close",
        "dsb close --close-browser",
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
fn a_session_may_stop_only_the_browser_service_it_started() {
    let ready = "服务已就绪:http://127.0.0.1:10049(pid 4242,jar /x/playwright-server.jar)";
    let other = "服务已就绪:http://127.0.0.1:10050(pid 4243,jar /x/playwright-server.jar)";
    let default = launched_browsers(
        "export A=1 && dsb server start --repo-dir /x 2>&1 | tail -30",
        ready,
    );
    assert_eq!(
        (default[0].port, default[0].pid, default[0].default),
        (10049, 4242, true)
    );
    for command in [
        "dsb server stop --repo-dir /x 2>&1 | tail -5; dsb server start --repo-dir /x",
        "dsb server restart --when-idle",
        "dsb server restart --help; dsb server stop",
        "/usr/local/bin/dsb server stop --port 10049",
    ] {
        assert!(manages_only_owned(command, &default), "{command}");
        assert!(!manages_only_owned(command, &[]), "{command}");
    }
    for command in [
        "dsb server stop --force",
        "dsb server stop --port 10050",
        "dsb server stop; dsb server stop --port=10050",
        "dsb server wipe-profile --yes",
        "dsb server stop; pkill -f deepseek-browser-use",
        "DSB_BASE_URL=http://localhost:10050 dsb server stop",
        "dsb --base-url http://localhost:10050 server stop",
        "dsb close --close-browser",
    ] {
        assert!(!manages_only_owned(command, &default), "{command}");
    }
    // A service on an explicit port is not what a command without one reaches.
    let second = launched_browsers("dsb server start --port 10050", other);
    assert!(manages_only_owned("dsb server stop --port 10050", &second));
    assert!(!manages_only_owned("dsb server stop", &second));
    // Printing the text, or finding a running service, starts nothing.
    assert!(launched_browsers("cat dsb.log", ready).is_empty());
    assert!(launched_browsers(
        "dsb server start",
        "服务已在运行:http://localhost:10049(端口 10049)"
    )
    .is_empty());
}

#[tokio::test]
async fn an_owned_browser_service_is_remembered_until_its_process_ends() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (ex, _rx, _manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    let stop = json!({"command":"dsb server stop"});
    let start = json!({"command":"dsb server start"});
    assert!(ex.manages_foreign_browser("Bash", &stop));
    let report = |pid: u32| {
        Ok(
            json!({"stdout":format!("服务已就绪:http://127.0.0.1:10049(pid {pid},jar a.jar)"),"stderr":""}),
        )
    };
    ex.record_launched_browser("Bash", &start, &report(std::process::id()));
    assert!(!ex.manages_foreign_browser("Bash", &stop));
    let mut ended = std::process::Command::new("node")
        .args(["-e", ""])
        .spawn()?;
    ended.wait()?;
    ex.record_launched_browser("Bash", &start, &report(ended.id()));
    assert!(ex.manages_foreign_browser("Bash", &stop));
    Ok(())
}

#[tokio::test]
async fn full_access_in_bypass_mode_may_stop_any_browser_service() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    let calls = [
        ("Bash", json!({"command":"dsb server restart --force"})),
        ("Browser", json!({"code":"await browserUse.shutdown()"})),
    ];
    for (full_access, mode, allowed) in [
        (true, PermissionMode::BypassPermissions, true),
        (false, PermissionMode::BypassPermissions, false),
        (true, PermissionMode::PlanMode, false),
    ] {
        manager.set_mode(mode.clone());
        for (name, input) in &calls {
            let denial = crate::permissions::with_full_access(full_access, async {
                ex.recovery_denial(name, input, "call")
            })
            .await;
            assert_eq!(denial.is_none(), allowed, "{full_access} {mode:?} {name}: {denial:?}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn only_full_access_in_bypass_mode_pushes_without_a_question() -> Result<()> {
    for (full_access, mode, expected) in [
        (true, PermissionMode::BypassPermissions, true),
        (false, PermissionMode::BypassPermissions, false),
        (true, PermissionMode::PlanMode, false),
        (true, PermissionMode::AskPermissions, false),
    ] {
        let dir = tempfile::tempdir()?;
        let (ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
        manager.set_mode(mode.clone());
        let ex = crate::permissions::with_full_access(full_access, async {
            ex.with_permission_manager(manager)
        })
        .await;
        let told = ex
            .system_prompt
            .is_some_and(|prompt| prompt.contains("Never use AskUserQuestion for an ordinary push"));
        assert_eq!(told, expected, "{full_access} {mode:?}");
    }
    Ok(())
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
async fn repeated_edit_requires_corrected_arguments_before_execution() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("fixture.ts");
    std::fs::write(&path, "keep\nremove\n")?;
    let (mut ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    manager.set_mode(PermissionMode::BypassPermissions);
    let read = json!({"file_path":path});
    let (_, output, failed) = ex.execute_tool_call("Read", &read, "read").await;
    assert!(!failed, "{output}");
    let mut edit = json!({"file_path":path,"old_string":"remove\n","replace_all":false});
    for attempt in 1..=3 {
        let (_, output, failed) = ex
            .execute_tool_call("Edit", &edit, &format!("edit-{attempt}"))
            .await;
        assert!(failed, "{output}");
        assert_eq!(
            output.contains("Tool not executed"),
            attempt == 3,
            "{output}"
        );
        assert_eq!(
            output.contains("REPEATED_FAILURE"),
            attempt >= 2,
            "{output}"
        );
        if attempt < 3 {
            assert!(output.contains("new_string"), "{output}");
        }
        let notice = ex.recovery_reminder(attempt, &[], &[])?.unwrap_or_default();
        assert_eq!(notice.contains("same Edit failed twice"), attempt == 2);
        assert_eq!(std::fs::read_to_string(&path)?, "keep\nremove\n");
    }
    edit["new_string"] = json!("");
    let (_, output, failed) = ex.execute_tool_call("Edit", &edit, "fixed").await;
    assert!(!failed, "{output}");
    assert_eq!(std::fs::read_to_string(path)?, "keep\n");
    Ok(())
}

#[test]
fn edit_retry_counts_only_matching_errors_and_resets_after_a_write() {
    let mut state = Recovery::default();
    let edit = json!({"file_path":"a","old_string":"x","new_string":"y"});
    let mismatch = Ok(json!({"success":false,"error":"not found"}));
    state.observe("Edit", &edit, "cwd", &Err(anyhow!("read failed")));
    state.observe("Edit", &edit, "cwd", &mismatch);
    assert!(!state.has_feedback());
    assert_eq!(state.guard("Edit", &edit, "cwd"), None);
    state.observe("Edit", &edit, "cwd", &mismatch);
    assert_eq!(state.guard("Edit", &edit, "cwd"), Some(Fault::RepeatedEdit));
    assert_eq!(state.guard("Edit", &edit, "other"), None);
    state.observe("Write", &json!({}), "cwd", &Ok(json!({"success":true})));
    assert_eq!(state.guard("Edit", &edit, "cwd"), None);
}


#[tokio::test]
async fn browser_owner_errors_do_not_add_redundant_system_reminders() -> Result<()> {
    let (backend, _) = crate::tools::browser::tests::mock().await;
    let mut recovery = Recovery::default();
    for (code, expected) in [("foreign", "BROWSER_OWNED_ELSEWHERE"), ("busy", "BROWSER_BUSY")] {
        let input = json!({"code":code});
        let result = backend.execute(std::path::Path::new("."), "session", &input).await;
        let (error, _) = crate::tools::browser::unpack_failure(&crate::tools::browser::pack_failure(result.as_ref().unwrap_err(), false));
        assert_eq!(recovery.observe("Browser", &input, ".", &Err(error)).unwrap().code(), expected);
        assert!(!recovery.has_feedback());
    }
    Ok(())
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
        "const r = await browserUse.close({closeBrowser: true})"
    ));
    assert!(!closes_shared_browser("return 'browserUse.shutdown()'"));
    let busy = json!({"code":"busy", "ensure_page":false});
    let (_, text, failed) = ex.execute_tool_call("Browser", &busy, "busy").await;
    assert!(failed && text.contains("BROWSER_BUSY"), "{text}");
    let script =
        json!({"code":"throw Error('oops')", "ensure_page":false, "args":{"key":"private"}});
    let (_, text, failed) = ex.execute_tool_call("Browser", &script, "uncertain").await;
    assert!(failed && text.contains("OUTCOME_UNKNOWN"), "{text}");
    assert!(text.contains("business result is still unknown"), "{text}");
    assert!(
        text.contains("failedStep") && text.contains("oops"),
        "{text}"
    );
    assert!(!text.contains("private") && !text.contains("example.test"));
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3); // busy, original action, one fixed read
        assert_eq!(calls[1]["id"], calls[2]["id"]);
        // The fixed read-only origin check, nothing of the script's args.
        assert_eq!(calls[2]["code"], ORIGIN_CHECK);
        assert!(!calls[2].to_string().contains("private"));
    }
    let write = json!({"code":"return 42", "state":true, "ensure_page":false});
    for input in [&script, &write] {
        let (_, text, failed) = ex.execute_tool_call("Browser", input, "repeat").await;
        assert!(failed && text.contains("not executed"), "{text}");
    }
    assert_eq!(calls.lock().unwrap().len(), 3);
    let hint = ex.recovery_reminder(1, &[], &[])?.unwrap();
    assert!(hint.contains("Do not resubmit"));
    let replay = json!({"code":" throw Error('oops');", "description":"retry"});
    assert!(ex.execute_tool_call("Browser", &replay, "replay").await.2);
    let verify = json!({"code":"return await page.title()", "ensure_page":false});
    assert!(!ex.execute_tool_call("Browser", &verify, "verify").await.2);
    assert_eq!(calls.lock().unwrap().len(), 4);
    Ok(())
}

#[tokio::test]
async fn unknown_outcome_origin_can_wait_more_than_three_batches_without_replaying() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    manager.set_mode(PermissionMode::BypassPermissions);
    let (backend, calls) = crate::tools::browser::tests::mock().await;
    ex = ex.with_browser(Some(backend));
    let script = json!({"code":"null response", "task_id":74});
    let inspect = json!({"code":ORIGIN_CHECK, "ensure_page":false});
    for i in 0..5 {
        let input = if i == 0 { &script } else { &inspect };
        let (_, text, failed) = ex.execute_tool_call("Browser", input, "wait").await;
        let timeout = if i == 0 { "7 seconds" } else { "25 seconds" };
        assert!(
            failed && text.contains(timeout) && text.contains("later"),
            "{text}"
        );
        ex.recovery_reminder(i + 1, &[], &[])?;
    }
    let (_, text, failed) = ex.execute_tool_call("Browser", &inspect, "inspect").await;
    assert!(!failed && text.contains("still unknown"), "{text}");
    ex.recovery_reminder(6, &[], &[])?;
    assert!(ex.execute_tool_call("Browser", &script, "replay").await.2);
    let title = json!({"code":"return await page.title()", "ensure_page":false});
    assert!(!ex.execute_tool_call("Browser", &title, "title").await.2);
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 8);
    assert!(calls[1..7]
        .iter()
        .all(|call| call["code"] == ORIGIN_CHECK && call["id"] == 74));
    Ok(())
}

#[tokio::test]
async fn unknown_outcome_failed_probe_keeps_lock_until_empty_args_check() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    manager.set_mode(PermissionMode::BypassPermissions);
    let (backend, calls) = crate::tools::browser::tests::mock().await;
    ex = ex.with_browser(Some(backend));
    let script = json!({"code":"null response", "ensure_page":false, "task_id":73});
    let (_, text, failed) = ex.execute_tool_call("Browser", &script, "uncertain").await;
    assert!(failed && text.contains("origin check failed"), "{text}");
    assert!(!text.contains("private"));
    assert_eq!(calls.lock().unwrap().len(), 2);
    ex.recovery_reminder(1, &[], &[])?;
    let inspect =
        json!({"code":"return await page.evaluate(() => location.origin)", "ensure_page":false});
    assert!(Fault::OutcomeUnknown
        .guidance()
        .contains(&inspect.to_string()));
    assert!(browser_inspection(&inspect));
    for (key, value) in [
        ("state", json!(true)),
        ("task_id", json!(72)),
        ("args", json!({"key":"private"})),
        ("args", Value::Null),
        ("ensure_page", json!(true)),
        ("code", json!("return await page.url()")),
    ] {
        let mut unsafe_call = inspect.clone();
        unsafe_call[key] = value;
        assert!(!browser_inspection(&unsafe_call));
        let (_, text, failed) = ex.execute_tool_call("Browser", &unsafe_call, key).await;
        assert!(failed && text.contains(&inspect.to_string()), "{text}");
    }
    assert_eq!(calls.lock().unwrap().len(), 2);
    let mut inspect = inspect;
    inspect["args"] = json!({});
    let (_, text, failed) = ex.execute_tool_call("Browser", &inspect, "inspect").await;
    assert!(!failed && text.contains("still unknown"), "{text}");
    assert!(!text.contains("private"));
    ex.recovery_reminder(2, &[], &[])?;
    for batch in 3..=5 {
        let (_, text, failed) = ex.execute_tool_call("Browser", &script, "again").await;
        assert!(failed && text.contains("Do not resubmit"), "{text}");
        assert_eq!(ex.recovery_reminder(batch, &[], &[]).is_err(), batch == 5);
    }
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|call| call["id"] == 73));
    assert_eq!(calls[1], calls[2]);
    Ok(())
}

/// A closed page can never pass the origin check. Waiting for it to pass would
/// keep the browser locked for the rest of the turn.
#[tokio::test]
async fn a_closed_page_unlocks_the_browser_but_never_the_same_script() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    manager.set_mode(PermissionMode::BypassPermissions);
    let (backend, calls) = crate::tools::browser::tests::mock().await;
    ex = ex.with_browser(Some(backend));
    let script = json!({"code":"throw Error('oops')", "ensure_page":false, "task_id":76});
    let (_, text, failed) = ex.execute_tool_call("Browser", &script, "uncertain").await;
    assert!(failed && text.contains("OUTCOME_UNKNOWN") && text.contains("has closed"), "{text}");
    assert!(!text.contains("private"), "{text}");
    // Nothing else of the batch runs before the model has seen it.
    let other = json!({"code":"return await page.title()", "ensure_page":false});
    assert!(ex.execute_tool_call("Browser", &other, "sibling").await.2);
    assert_eq!(calls.lock().unwrap().len(), 2);
    let hint = ex.recovery_reminder(1, &[], &[])?.unwrap();
    assert!(hint.contains("call Browser again"), "{hint}");
    assert!(ex.execute_tool_call("Browser", &script, "replay").await.2);
    assert_eq!(calls.lock().unwrap().len(), 2);
    let (_, text, failed) = ex.execute_tool_call("Browser", &other, "verify").await;
    assert!(!failed, "{text}");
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
    assert_eq!(hint.matches("shared browser service").count(), 1);
    assert!(hint.find("shared browser service").unwrap() < hint.find("/vault").unwrap());
    assert!(!hint.contains("injection"));
    assert!(ex.execute_tool_call("Bash", &stop, "again").await.2);
    assert!(ex.recovery_reminder(2, &[], &[])?.is_none());
    assert!(ex.execute_tool_call("Bash", &stop, "again2").await.2);
    assert!(ex.recovery_reminder(3, &[], &[]).is_err());
    Ok(())
}

#[tokio::test]
async fn vault_steer_cannot_inherit_or_grant_foreground_access() -> Result<()> {
    use crate::services::input_queue::QueueOrigin;
    let dir = tempfile::tempdir()?;
    let paths = crate::runtime::RuntimePaths::new(dir.path().join("queue"))?;
    let store = crate::runtime::SessionStore::new(paths.open_database()?);
    let id = store.create(dir.path(), "model", "provider")?;
    let shard = store.db.open_session(&id)?;
    let owner = Arc::new(std::sync::Mutex::new(shard.delivery_owner()?));
    let (mut ex, _rx, manager) = auto_permission_tests::executor(dir.path(), "http://127.0.0.1:1");
    manager.set_mode(PermissionMode::BypassPermissions);
    ex.turn_delivery = Arc::downgrade(&owner);
    ex.goal_db = Some(store.db.clone());
    ex.conv_id = Some(id);
    ex.vault_frontend = true;
    let query = json!({"command":"dc-vault list demo --json", "shell":"brush"});
    shard.enqueue_cli_input(QueueOrigin::TaskNotification, "task completed")?;
    assert_eq!(ex.deliver_queued_inputs(true).await?.len(), 1);
    assert!(ex.recovery_reminder(0, &[], &[])?.is_none());
    // Rebuilding the same executor's history is not a new request.
    ex.reload_history(&shard)?;
    assert!(ex.vault_for_call("Bash", &query, Some("before")).is_some());
    ex.recovery.pending.insert(Fault::VaultLocked);
    for iteration in 1..=2 {
        shard.enqueue_cli_input(QueueOrigin::User, "continue")?;
        let inputs = ex.deliver_queued_inputs(true).await?;
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].prompt_origin.as_deref(), Some("typed"));
        assert!(ex.vault_for_call("Bash", &query, Some("after")).is_none());
        if iteration == 1 {
            let notice = ex.recovery_reminder(1, &inputs, &[])?.unwrap();
            assert!(notice.contains("mid-turn input ended"), "{notice}");
            assert!(!notice.contains("unlock /vault"));
            assert!(ex.recovery_reminder(2, &[], &[])?.is_none());
            ex.reload_history(&shard)?;
            for request in [
                json!({"skill":"dc-vault"}),
                json!({"skill":"dc-vault","mode":"recall"}),
            ] {
                let result = ex.execute_skill_tool(&request).await?;
                assert_eq!(result["execution"], "unavailable");
                assert!(result["instructions"].is_null());
                assert!(result["result"]
                    .as_str()
                    .unwrap()
                    .contains("mid-turn input ended"));
            }
        }
        let denied = ex.recovery_denial("Bash", &query, "after").unwrap();
        assert!(denied.contains("VAULT_NEEDS_USER_MESSAGE"), "{denied}");
        assert!(denied.contains("mid-turn input ended"), "{denied}");
        assert!(!denied.contains("did not start") && !denied.contains("unlocked"));
        let hint = ex.recovery_reminder(iteration, &inputs, &[])?.unwrap();
        assert!(
            hint.contains("mid-turn") && hint.contains("terminal is idle"),
            "{hint}"
        );
        assert!(hint.contains("Do not request an unlock"));
        assert!(!hint.contains("send any message"));
    }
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
