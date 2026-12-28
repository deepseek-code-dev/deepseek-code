use super::*;

#[test]
fn measured_growth_uses_the_same_prefix_free_window_as_tool_replay() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut executor, _events, _) =
        auto_permission_tests::executor(root.path(), "http://127.0.0.1:1");
    executor.session_prefix = vec![
        json!({"role":"user", "content":"fixed reminder ".repeat(1000)}),
        json!({"role":"assistant", "content":"Ready."}),
    ];
    let history = vec![json!({"role":"user", "content":"Inspect evidence."})];
    let mut sent = executor.session_prefix.clone();
    sent.extend_from_slice(&history);
    let mut snapshot = json!({"normalizedUsage":{"input_uncached":500,"cache_read":9500}});
    executor.record_request_usage(&mut snapshot, &sent);
    assert_eq!(executor.last_reported_input_tokens, Some(10_000));
    assert_eq!(
        executor.last_request_message_tokens,
        Some(TokenCounter::estimate(&history) as u64)
    );
    Ok(())
}

#[test]
fn handled_failures_rejects_foreground_results_and_unknown_ids() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut executor, _events, _) =
        auto_permission_tests::executor(root.path(), "http://127.0.0.1:1");
    executor.messages = vec![json!({
        "role":"tool", "tool_call_id":"script",
        "content":json!({"task_id":"job", "status":"failed", "execution":"foreground",
            "requires_acknowledgement":false}).to_string()
    })];
    for id in ["job", "unknown"] {
        let error = executor
            .stage_handled_failures(&json!({"handledFailures":[id]}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("failed <task-notification>"), "{error}");
        assert!(error.contains("Foreground failures need no acknowledgement"));
        assert!(executor.handled_failures.is_empty());
    }
    Ok(())
}

#[test]
fn live_inputs_record_only_sampled_deliveries_and_explicit_failures() -> Result<()> {
    use crate::services::input_queue::DeliveredInput;
    let failure = "<task-notification><task-id>old</task-id><status>failed</status><summary>build</summary></task-notification>";
    let success = failure.replace("old", "new").replace("failed", "completed");
    for compacted in [false, true] {
        for anthropic in [false, true] {
            let root = tempfile::tempdir()?;
            let (mut executor, _events, _) =
                auto_permission_tests::executor(root.path(), "http://127.0.0.1:1");
            executor.messages.clear();
            executor.in_flight_window = compacted.then(|| InFlightWindow {
                shard_users: Default::default(),
                boundary_len: 0,
                reminder_row: None,
            });
            let mut wire = Vec::new();
            for (id, origin, text) in [
                ("quote", "typed", failure),
                ("first", "task_notification", failure),
                ("second", "task_notification", &success),
                ("third", "peer", "report"),
            ] {
                let mut input = DeliveredInput::resolve(None, "s", text.to_owned());
                input.message_id = Some(id.to_owned());
                input.prompt_origin = Some(origin.to_owned());
                let row = if anthropic {
                    json!(AnthropicMessage {
                        role: "user".into(),
                        content: multimodal::anthropic_content(&input.content)?
                    })
                } else {
                    json!(rendering::openai_user_text(text.to_owned()))
                };
                wire.push(row);
                executor.remember_live_input(&input, &wire)?;
            }
            if let Some(state) = &executor.in_flight_window {
                assert_eq!(state.shard_users.len(), 4);
                assert_eq!(executor.messages.len(), wire.len());
            }
            for invalid in [
                json!({"handledFailures":["old", "new"]}),
                json!({"handledFailures":["old", "old"]}),
                json!({"handledFailures":["old"],"status":"completed"}),
                json!({"handledFailures":[]}),
            ] {
                assert!(executor.stage_handled_failures(&invalid).is_err());
                assert!(executor.handled_failures.is_empty());
            }
            executor.stage_handled_failures(&json!({"handledFailures":["old"]}))?;
            let mut record = |reason: &str, sent: &[Value]| {
                let mut snapshot = json!({"status":"completed","finishReason":reason,
                    "responseBlocks":[{"type":"text","text":"Received."}]});
                executor.record_request_usage(&mut snapshot, sent);
                snapshot
            };
            assert!(record("tool_calls", &wire)["handledTaskFailures"].is_null());
            let partial = record("stop", &wire[1..]);
            assert_eq!(partial["sampledHostInputs"], json!(["second", "third"]));
            assert!(partial["handledTaskFailures"].is_null());
            let final_reply = record(if anthropic { "end_turn" } else { "stop" }, &wire);
            assert_eq!(
                final_reply["sampledHostInputs"],
                json!(["first", "second", "third"])
            );
            assert_eq!(final_reply["handledTaskFailures"], json!(["first"]));
            assert!(final_reply["taskNotificationReplies"].is_null());
        }
    }
    Ok(())
}

#[test]
fn legacy_reminders_wait_for_all_parallel_tool_outputs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut executor, _events, _) =
        auto_permission_tests::executor(root.path(), "http://127.0.0.1:1");
    let ids = ["Read_0", "Read_1", "Grep_2", "Grep_3"];
    let calls = ids.map(|id| {
        let name = id.split('_').next().unwrap();
        json!({"type":"function","id":id,"function":{"name":name,"arguments":"{}"}})
    });
    executor.messages = vec![json!({"role":"assistant","content":"","tool_calls":calls})];
    executor.messages.extend(
        ids.map(|id| json!({"role":"tool","tool_call_id":id,"content":format!("result {id}")})),
    );
    executor
        .messages
        .push(json!({"role":"user","content":"Continue"}));
    let reminder = "<system-reminder>Read multiple files in a single `Read` call</system-reminder>";
    executor.record_anchored("after-call:Grep_2".into(), vec![reminder.into()]);
    executor.record_anchored("after-call:Grep_3".into(), vec!["second notice".into()]);

    let rows = json!(executor.build_openai_messages()?);
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(rows[i + 1]["tool_call_id"], *id, "{}", rows[i + 1]);
        assert_eq!(rows[i + 1]["content"], format!("result {id}"));
    }
    assert_eq!(rows[5]["role"], "user");
    assert_eq!(rows[5]["content"], reminder);
    assert_eq!(rows[6]["content"], "second notice");
    assert_eq!(rows[7]["content"], "Continue");

    // When the wire ID was also a real batch end, replay there only.
    executor.messages.splice(
        ..0,
        [
            json!({"role":"assistant","content":"","tool_calls":[calls[2]]}),
            json!({"role":"tool","tool_call_id":"Grep_2","content":"earlier"}),
        ],
    );
    let rows = json!(executor.build_openai_messages()?);
    assert_eq!(rows[2]["content"], reminder);
    assert_eq!(rows[7]["tool_call_id"], "Grep_3");
    assert_eq!(rows[8]["content"], "second notice");
    assert_eq!(rows[9]["content"], "Continue");

    // Anthropic stores a batch in a single user row, even across a switch.
    executor.messages = vec![json!({"role":"user","content":[
        {"type":"tool_result","tool_use_id":"Grep_2","content":"2"},
        {"type":"tool_result","tool_use_id":"Grep_3","content":"3"}
    ]})];
    let rows = json!(executor.build_anthropic_messages()?);
    assert_eq!(rows[0]["content"][1]["tool_use_id"], "Grep_3");
    assert_eq!(rows[0]["content"][2]["text"], reminder);
    assert_eq!(rows[0]["content"][3]["text"], "second notice");
    Ok(())
}

#[test]
fn batch_reminders_are_scoped_to_the_response_even_when_tail_ids_repeat() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut executor, _events, _) =
        auto_permission_tests::executor(root.path(), "http://127.0.0.1:1");
    executor.messages.clear();
    for request in ["first", "second"] {
        executor.messages.extend([
            json!({"role":"assistant","content":"","tool_calls":[
                {"id":"Grep_2","type":"function","function":{"name":"Grep","arguments":"{}"}}
            ]}),
            json!({"role":"tool","tool_call_id":"Grep_2","content":"ok","_response_id":request}),
        ]);
    }
    let mut live = executor.build_openai_messages()?;
    executor.anchor_response(Some("second"), live.len());
    executor.push_openai_reminder(&mut live, "second batch only".into());
    let replay = json!(executor.build_openai_messages()?);
    assert_eq!(replay, json!(live));
    assert_eq!(replay[4]["content"], "second batch only");
    assert!(replay[3].get("_response_id").is_none());
    Ok(())
}

#[test]
fn reminder_follows_the_last_delivery_without_leaking_across_cuts() {
    let root = tempfile::tempdir().unwrap();
    let (mut executor, _events, _) =
        auto_permission_tests::executor(root.path(), "http://127.0.0.1:1");
    executor.messages = vec![
        json!({"role":"user","id":"cut-1","origin":"compaction","content":"summary"}),
        json!({"role":"user","_delivery_id":"notice","content":"carried"}),
    ];
    let anchor = executor.turn_start_anchor();
    executor.anchor_reminders(anchor, 2);
    let mut live = executor.build_openai_messages().unwrap();
    executor.push_openai_reminder(&mut live, "first binding".into());
    assert_eq!(
        json!(executor.build_openai_messages().unwrap()),
        json!(live)
    );

    executor.messages[0]["id"] = json!("cut-2");
    let mut live = executor.build_openai_messages().unwrap();
    assert_eq!(live.len(), 2);
    let mut input = crate::services::input_queue::DeliveredInput::resolve(None, "s", "late".into());
    input.message_id = Some("late-id".into());
    input.prompt_origin = Some("task_notification".into());
    executor.messages.push(input.model_message());
    live.push(rendering::openai_user_text(input.text.clone()));
    executor.anchor_after_input(Some(&input), live.len());
    executor.push_openai_reminder(&mut live, "new binding".into());
    assert_eq!(
        json!(executor.build_openai_messages().unwrap()),
        json!(live)
    );
    let anthropic = json!(executor.build_anthropic_messages().unwrap());
    assert!(anthropic[2].to_string().contains("new binding"));
    assert!(!anthropic.to_string().contains("first binding"));

    input.message_id = None;
    executor.anchor_after_input(Some(&input), live.len());
    executor.push_openai_reminder(&mut live, "temporary".into());
    assert!(!json!(executor.build_openai_messages().unwrap())
        .to_string()
        .contains("temporary"));
}

#[tokio::test(start_paused = true)]
async fn durable_permission_survives_detach_delay_and_cancels_without_execution() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    for outcome in [
        "approve",
        "app-approve",
        "app-deny",
        "app-mode-changed",
        "disconnect",
        "shutdown",
        "ordinary-timeout",
    ] {
        let root = tempfile::tempdir().unwrap();
        let provider = ResolvedProvider {
            provider: serde_json::from_value(json!({"id":"fixture","name":"fixture","base_url":"http://127.0.0.1:1","api_key":"unused","api_format":"openai","models":[],"enabled":true})).unwrap(),
            model: serde_json::from_value(json!({"id":"fixture","name":"fixture","enabled":true,"supports_vision":false,"supports_web_search":false})).unwrap(),
        };
        let (tx, mut events) = mpsc::channel(16);
        let mut executor = ToolLoopExecutor::new(
            provider,
            vec![],
            None,
            128,
            tx,
            root.path().to_string_lossy().into_owned(),
            ReasoningMode::Standard,
        );
        executor.durable_user_input = matches!(outcome, "approve" | "disconnect" | "shutdown");
        let permissions = std::sync::Arc::new(crate::permissions::PermissionManager::new(
            std::sync::Arc::new(crate::permissions::AuditLogger::new(64)),
        ));
        if outcome == "app-mode-changed" {
            permissions.set_mode(crate::permissions::PermissionMode::AskPermissions);
            executor = executor.with_permission_manager(permissions.clone());
        }
        let mut executor = executor.with_durable_approvals(outcome.starts_with("app-"));
        let waiters = executor.get_answer_waiters();
        let task = tokio::spawn(async move {
            executor
                .execute_ask_user_confirmation(
                    "Write",
                    &json!({"file_path":"approval.txt","content":"exactly once"}),
                    "write-once",
                    "approve",
                )
                .await
        });
        let EngineEvent::ToolPermission { request_id, .. } = events.recv().await.unwrap() else {
            panic!("Missing permission request");
        };
        tokio::time::advance(Duration::from_secs(401)).await;
        tokio::task::yield_now().await;
        assert!(!root.path().join("approval.txt").exists());
        if outcome == "ordinary-timeout" {
            assert!(task.await.unwrap().2);
            assert!(waiters.lock().await.is_empty());
            continue;
        }
        assert!(
            !task.is_finished(),
            "{outcome} must still await this exact request"
        );
        let sender = waiters.lock().await.remove(&request_id).unwrap();
        match outcome {
            "approve" | "app-approve" => {
                sender.send("yes".into()).unwrap();
                let (_, output, failed) = task.await.unwrap();
                assert!(!failed, "{output}");
                assert_eq!(
                    std::fs::read_to_string(root.path().join("approval.txt")).unwrap(),
                    "exactly once"
                );
                assert!(
                    waiters.lock().await.remove(&request_id).is_none(),
                    "Approval cannot be delivered twice"
                );
            }
            "app-deny" => {
                sender.send("no".into()).unwrap();
                assert!(task.await.unwrap().2);
            }
            "app-mode-changed" => {
                permissions.set_mode(crate::permissions::PermissionMode::DontAsk);
                tokio::time::advance(Duration::from_secs(1)).await;
                let (_, _, failed) = tokio::time::timeout(Duration::from_secs(1), task)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(failed);
                assert!(sender.send("yes".into()).is_err());
            }
            "disconnect" => {
                drop(sender);
                assert!(task.await.unwrap().2);
            }
            "shutdown" => {
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
                assert!(sender.send("yes".into()).is_err());
            }
            _ => unreachable!(),
        }
        if !matches!(outcome, "approve" | "app-approve") {
            assert!(!root.path().join("approval.txt").exists());
        }
    }
}
