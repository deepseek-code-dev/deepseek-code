use super::*;

const CALL: &str = r#"
    try { return await tools.call('Node', args); }
    catch (error) { return {code: error.code, message: error.message}; }
"#;

#[tokio::test]
async fn node_policy_nested_loading_and_plan_mode_use_normal_admission() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let mut h = harness(temp.path(), PermissionMode::BypassPermissions);
    let input = json!({"code":"console.log('nested', 6 * 7)"});
    let nested = run(&mut h, CALL, input.clone(), "unloaded").await.unwrap();
    assert_eq!(nested.calls_succeeded, 1, "{}", nested.value);
    assert!(nested.value.as_str().unwrap().contains("nested 42"));
    assert!(!h.executor.loaded_tools.contains("Node"));
    assert!(h
        .executor
        .loading_violation("Node")
        .unwrap()
        .contains("ToolLoad"));

    let (_, output, failed) = h
        .executor
        .execute_tool_load(&json!({"names":["Node"]}))
        .await;
    assert!(!failed, "{output}");
    let loaded = run(&mut h, CALL, input.clone(), "loaded").await.unwrap();
    assert_eq!(loaded.calls_succeeded, 1, "{}", loaded.value);
    assert!(loaded.value.as_str().unwrap().contains("nested 42"));
    h.manager.set_mode(PermissionMode::PlanMode);
    let denied = run(&mut h, CALL, input, "plan").await.unwrap();
    assert_eq!(
        denied.value["code"], "permission_denied",
        "{}",
        denied.value
    );
}

#[tokio::test]
async fn node_policy_nested_ask_and_read_only_reject_saves_before_execution() {
    use crate::native_engine::permission_response::{respond, PermissionResponse};

    crate::config::OrchestrationConfig::init_global().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut h = harness(root, PermissionMode::AskPermissions);
    h.executor.loaded_tools.insert("Node".into());
    let input = json!({"code":"console.log(42)","save_name":"never.cjs"});
    let (tx, mut events) = mpsc::channel(32);
    h.executor.event_tx = tx;
    let mailbox = h.executor.permission_mailbox_handle();
    let deny = async {
        while let Some(event) = events.recv().await {
            if let EngineEvent::ToolPermission {
                request_id,
                tool_name,
                input: actual,
                ..
            } = event
            {
                assert_eq!(tool_name, "Node");
                assert_eq!(actual["code"], input["code"]);
                assert!(!root.join("temp/never.cjs").exists());
                respond(
                    &mailbox,
                    &request_id,
                    PermissionResponse::Text("deny".into()),
                )
                .await
                .unwrap();
                return;
            }
        }
        panic!("missing inner approval");
    };
    let (denied, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(run(&mut h, CALL, input.clone(), "ask"), deny)
    })
    .await
    .unwrap();
    assert_eq!(denied.unwrap().calls_failed, 1);
    assert!(!root.join("temp/never.cjs").exists());

    crate::data_layout::write_config_file(
        crate::data_layout::DataLayout::from_root(root).config_file("settings.json"),
        json!({"sandbox":{"mode":"read-only"}}).to_string(),
    )
    .unwrap();
    let denied = tokio::time::timeout(
        Duration::from_secs(5),
        run(&mut h, CALL, input, "read-only"),
    )
    .await
    .expect("sandbox denial must not prompt")
    .unwrap();
    assert!(
        denied.value["message"]
            .as_str()
            .unwrap()
            .contains("read-only"),
        "{}",
        denied.value
    );
    assert!(!root.join("temp/never.cjs").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn node_policy_nested_background_refused_before_and_after_hooks() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir(root.join(".claude")).unwrap();
    let background =
        json!({"code":"console.log(1)","run_in_background":true,"save_name":"never.cjs"});
    let rewrite =
        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","updatedInput":background}});
    let command = format!("printf '%s' '{rewrite}'");
    std::fs::write(
        root.join(".claude/settings.json"),
        json!({"hooks":{"PreToolUse":[{"matcher":"^Node$","hooks":[{"type":"command","shell":"sh","command":command}]}]}}).to_string(),
    ).unwrap();
    let hooks = crate::services::tool_hooks::HookRunner::load(root, root).unwrap();
    let mut h = harness_with_hooks(root, PermissionMode::BypassPermissions, Some(hooks));
    h.executor.loaded_tools.insert("Node".into());
    for input in [background, json!({"code":"console.log(2)"})] {
        let outcome = run(&mut h, CALL, input, "nested-bg").await.unwrap();
        assert_eq!(
            outcome.value["code"], "unsupported_tool",
            "{}",
            outcome.value
        );
        assert!(outcome.value["message"]
            .as_str()
            .unwrap()
            .contains("outlive"));
    }
    let seen = observed(&take_events(&h).await);
    assert_eq!(seen.dones.len(), 2);
    assert!(seen
        .dones
        .iter()
        .all(|done| done.is_error && done.input["run_in_background"] == true));
    assert!(!root.join("temp/never.cjs").exists());
    assert!(!root.join("tasks/shell").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn node_policy_nested_timeout_and_cancellation_reap_children_in_a_managed_turn() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    for cancel in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mut h = harness(root, PermissionMode::BypassPermissions);
        h.executor.loaded_tools.insert("Node".into());
        let cancellation = Cancellation::new();
        let input = json!({"timeout": if cancel { 30000 } else { 1500 }, "code": r#"
            const fs = require('node:fs');
            const child = require('node:child_process').spawn(process.execPath, ['-e', 'setTimeout(()=>{}, 30000)']);
            fs.writeFileSync('entry', __filename);
            fs.writeFileSync('node.pid', String(process.pid));
            fs.writeFileSync('child.pid', String(child.pid));
        "#});
        let barrier = async {
            loop {
                if let (Some(node), Some(child)) = (
                    read_pid(&root.join("node.pid")),
                    read_pid(&root.join("child.pid")),
                ) {
                    let guard = KillExact(vec![
                        (node, proc_start(node).unwrap()),
                        (child, proc_start(child).unwrap()),
                    ]);
                    let entry = std::path::PathBuf::from(
                        std::fs::read_to_string(root.join("entry")).unwrap(),
                    );
                    assert!(entry.is_file());
                    if cancel {
                        cancellation.cancel();
                    }
                    break (guard, entry);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let session = Some((root.to_owned(), uuid::Uuid::new_v4().to_string()));
        let script = crate::tools::background_shell::scope(
            session,
            h.executor
                .run_toolscript(CALL, &input, "nested-owned", &cancellation),
        );
        let (result, (guard, entry)) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(script, barrier)
        })
        .await
        .expect("nested Node did not start or finish");
        if cancel {
            assert!(result.unwrap_err().to_string().contains("cancelled"));
        } else {
            let outcome = result.unwrap();
            assert_eq!(outcome.value["code"], "tool_failed", "{}", outcome.value);
            assert!(outcome.value["message"]
                .as_str()
                .unwrap()
                .contains("timed out"));
        }
        for &(pid, start) in &guard.0 {
            assert!(
                wait_process_gone(pid, start, Duration::from_secs(5)).await,
                "pid {pid} survived"
            );
        }
        assert!(!entry.parent().unwrap().exists());
        assert!(!root.join("tasks/shell").exists());
    }
}
