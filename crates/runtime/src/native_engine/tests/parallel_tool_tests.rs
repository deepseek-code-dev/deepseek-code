use super::*;

fn provider() -> ResolvedProvider {
    ResolvedProvider {
        provider: serde_json::from_value(json!({"id":"fixture","name":"fixture","base_url":"http://127.0.0.1:1","api_key":"unused","api_format":"openai","models":[],"enabled":true})).unwrap(),
        model: serde_json::from_value(json!({"id":"fixture","name":"fixture","enabled":true,"supports_vision":false,"supports_web_search":false})).unwrap(),
    }
}

fn executor(root: &std::path::Path) -> ToolLoopExecutor {
    let (tx, _rx) = mpsc::channel(64);
    let manager = crate::runtime::default_permissions();
    manager.set_mode(crate::permissions::PermissionMode::BypassPermissions);
    ToolLoopExecutor::new(
        provider(),
        vec![],
        None,
        128,
        tx,
        root.to_string_lossy().into_owned(),
        ReasoningMode::Standard,
    )
    .with_conv_id("parallel-fixture".into())
    .with_permission_manager(manager)
}

fn call(id: &str, name: &str, input: Value, concurrent: bool) -> PendingToolCall {
    PendingToolCall {
        provider_id: id.into(),
        id: id.into(),
        name: name.into(),
        input,
        concurrent,
    }
}

#[tokio::test]
async fn codegraph_body_is_read_evidence_before_edit_and_external_changes_still_fail() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join(".codegraph")).unwrap();
    let file = temp.path().join("sample.rs");
    std::fs::write(&file, "fn old() {}\n").unwrap();
    let mut executor = executor(temp.path());
    let source = "**Source Code**\n**`sample.rs`** — old\n```rust\n1\tfn old() {}\n```";
    executor
        .complete_tool_call(
            "mcp__codegraph__codegraph_explore",
            "explore",
            None,
            (json!({}), source.into(), false),
        )
        .await;
    let result = executor
        .execute_tool_call(
            "Edit",
            &json!({"file_path":"sample.rs","old_string":"old","new_string":"new"}),
            "edit",
        )
        .await;
    assert!(!result.2, "{}", result.1);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "fn new() {}\n");
    std::fs::write(&file, "externally changed\n").unwrap();
    let result = executor
        .execute_tool_call(
            "Write",
            &json!({"file_path":"sample.rs","content":"overwrite"}),
            "write",
        )
        .await;
    assert!(result.2);
    assert!(result.1.contains("modified since read"));
}

#[tokio::test]
async fn shell_files_respects_versions_denies_and_keeps_receipts_after_failure() -> Result<()> {
    use crate::permissions::rules::PermissionAction;
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().canonicalize()?;
    let file = workspace.join("existing");
    std::fs::write(&file, "one\n")?;
    let mut engine = executor(&workspace);
    let bash = |command: &str| json!({"shell":"brush", "command":command});
    let write = bash("dc-write existing --content overwritten");
    let (_, text, failed) = engine.execute_tool_call("Bash", &write, "unread").await;
    assert!(failed && text.contains("not been read"), "{text}");
    let (_, text, failed) = engine
        .execute_tool_call("Bash", &bash("dc-read existing"), "read")
        .await;
    assert!(!failed && text.contains("one"), "{text}");
    std::fs::write(&file, "external\n")?;
    let (_, text, failed) = engine.execute_tool_call("Bash", &write, "stale").await;
    assert!(failed && text.contains("modified since read"), "{text}");
    assert_eq!(std::fs::read_to_string(&file)?, "external\n");

    let command =
        bash("dc-read existing && dc-edit existing --old external --new done >/dev/null && false");
    let (_, text, failed) = engine.execute_tool_call("Bash", &command, "edited").await;
    assert!(failed, "{text}");
    let value: Value = serde_json::from_str(text.strip_prefix("Error: ").unwrap_or(&text))?;
    let receipt = &value["file_tool_results"][0];
    assert_eq!(receipt["tool_name"], "Edit", "{text}");
    assert_eq!(receipt["result"]["file_change"]["added"], 1);
    assert_eq!(std::fs::read_to_string(&file)?, "done\n");
    assert!(engine
        .turn_writes
        .reminders(None, "")
        .unwrap()
        .contains("existing"));

    engine
        .permission_manager
        .as_ref()
        .unwrap()
        .set_session_rules(
            "parallel-fixture",
            [("Write".into(), PermissionAction::Deny)]
                .into_iter()
                .collect(),
        );
    let (_, text, failed) = engine.execute_tool_call("Bash", &write, "denied").await;
    assert!(failed, "{text}");
    assert_eq!(std::fs::read_to_string(&file)?, "done\n");
    assert!(engine.turn_writes.reminders(None, "").is_none());
    Ok(())
}

#[tokio::test]
async fn codegraph_read_hints_follow_visible_mcp_ranges_and_edits() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let file = temp.path().join("sample.rs");
    std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\nsix\n")?;
    let mut executor = executor(temp.path());
    let name = "mcp__codegraph__codegraph_explore";
    let view = "**Source Code**\n**`sample.rs`** — old\n```rust\n1\tone\n2\ttwo\n... (gap) ...\n5\tfive\n6\tsix\n```";
    let content = McpOutput::from_transport(&json!({"content":[{"type":"text","text":view}]}))?;
    executor.finish_mcp_output("explore", name, &json!({}), view, false, Some(content))?;
    let hint = "CodeGraph already returned lines 1-2, 5-6 of this file. Read only gaps (offset/limit).";
    for (bounds, expect_hint) in [
        (json!({}), true),
        (json!({"offset":0,"limit":3}), true),
        (json!({"offset":2,"limit":2}), false), // exactly half
        (json!({"offset":3,"limit":2}), false), // just the gap
        (json!({"offset":5}), true),            // clip default limit at EOF
        (json!({"offset":7}), false),
    ] {
        let mut input = bounds;
        input["file_path"] = json!(file);
        let original = crate::tools::read::execute(input.clone(), temp.path().to_str().unwrap())?;
        let (_, output, failed) = executor.execute_tool_call("Read", &input, "read").await;
        assert!(!failed, "{output}");
        let read: Value = serde_json::from_str(&output)?;
        let body = original["content"].as_str().unwrap();
        assert_eq!(
            read["content"],
            if expect_hint {
                format!("{body}\n{hint}")
            } else {
                body.into()
            }
        );
    }
    let batch = json!({"files":[{"file_path":"missing.rs"},{"file_path":"sample.rs"}]});
    let (_, output, _) = executor.execute_tool_call("Read", &batch, "batch").await;
    assert!(serde_json::from_str::<Value>(&output)?["content"]
        .as_str()
        .unwrap()
        .ends_with(&format!("sample.rs: {hint}")));
    let (_, output, failed) = executor
        .execute_tool_call(
            "Edit",
            &json!({"file_path":"sample.rs","old_string":"one","new_string":"new"}),
            "edit",
        )
        .await;
    assert!(!failed, "{output}");
    let (_, output, failed) = executor
        .execute_tool_call("Read", &json!({"file_path":"sample.rs"}), "after-edit")
        .await;
    assert!(!failed && !output.contains("CodeGraph"), "{output}");
    Ok(())
}

#[test]
fn codegraph_bash_tracks_the_preview_not_the_saved_output() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().join("other project");
    std::fs::create_dir(&project)?;
    let file = project.join("test.txt");
    std::fs::write(&file, "visible\nhidden\n")?;
    let paths = crate::runtime::RuntimePaths::new(temp.path().join("data"))?;
    let mut executor =
        executor(temp.path()).with_search_config_path(paths.layout().config_file("config.json"));
    let stdout = format!(
        "**Source Code**\n**`test.txt`**\n```text\n1\tvisible\n{}\n2\thidden\n{}\n```",
        " ".repeat(40000),
        " ".repeat(40000)
    );
    let raw = json!({"stdout":stdout,"stderr":"","exit_code":0,"cwd":temp.path()}).to_string();
    let read = json!({"file_path":file});
    for (command, failed, hint) in [
        ("echo 'codegraph explore'", false, false),
        ("codegraph explore -p 'other project' x", true, false),
        ("codegraph explore -p 'other project' x", false, true),
    ] {
        let input = json!({"command":command});
        let tc = call("bash", "Bash", input.clone(), false);
        let preview = executor.completed_model_text(&tc, &input, &raw, failed)?;
        assert!(!preview.contains("2\thidden"));
        let result = crate::tools::read::execute(read.clone(), temp.path().to_str().unwrap())?;
        let (out, _) = executor.finish_builtin("Read", &read, "read", Ok(result));
        assert_eq!(
            out.contains("CodeGraph already returned lines 1-1 of this file"),
            hint,
            "{out}"
        );
    }
    Ok(())
}

#[test]
fn batches_group_only_consecutive_concurrency_safe_calls() {
    let calls: Vec<_> = [true, true, false, true, false, true, true]
        .into_iter()
        .enumerate()
        .map(|(index, concurrent)| call(&index.to_string(), "Read", json!({}), concurrent))
        .collect();
    let sizes: Vec<_> = tool_batches(&calls)
        .iter()
        .map(|batch| batch.len())
        .collect();
    assert_eq!(sizes, [2, 1, 1, 1, 2]);
    assert!(tool_batches(&[]).is_empty());
}

#[test]
fn only_reading_calls_are_concurrency_safe() {
    let temp = tempfile::tempdir().unwrap();
    let executor = executor(temp.path());
    for (name, input, safe) in [
        ("Read", json!({"file_path":"a"}), true),
        ("Grep", json!({"pattern":"a"}), true),
        ("WebFetch", json!({"url":"https://example.com"}), true),
        ("Bash", json!({"command":"git status && ls -la"}), true),
        ("Bash", json!({"command":"rm -rf build"}), false),
        ("Bash", json!({"command":"cat a > b"}), false),
        (
            "Bash",
            json!({"command":"ls","run_in_background":true}),
            false,
        ),
        ("Write", json!({"file_path":"a","content":""}), false),
        ("Edit", json!({"file_path":"a"}), false),
        ("Agent", json!({"prompt":"x"}), false),
        ("AskUserQuestion", json!({}), false),
        ("mcp__server__read", json!({}), false),
    ] {
        assert_eq!(
            executor.is_concurrency_safe(name, &input),
            safe,
            "{name} {input}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn parallel_tool_durations_measure_each_body() {
    use super::occurrence_identity_tests::*;
    use std::process::Command;

    for anthropic in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        assert!(Command::new("mkfifo")
            .arg(temp.path().join("slow"))
            .status()
            .unwrap()
            .success());
        // The writer's open waits for cat, so the sleep is inside the slow call.
        let mut writer = tokio::process::Command::new("sh")
            .current_dir(temp.path())
            .args(["-c", "{ sleep 1; echo slow; } > slow"])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let calls = [
            (
                "slow",
                "Bash",
                json!({"command":"cat slow", "shell":"bash", "timeout":5000}),
            ),
            ("fast", "Read", json!({"file_path":"first.txt"})),
        ];
        let responses = if anthropic {
            vec![anthropic_two_tool_uses(&calls), anthropic_text("DONE")]
        } else {
            vec![openai_two_tool_calls(&calls), openai_text("DONE")]
        };
        let (done, requests) = run_fixture_in(temp.path(), anthropic, responses).await;
        assert_eq!(result_ids(&requests[1], anthropic), ["slow", "fast"]);
        assert_eq!(done.len(), 2);
        assert_eq!((&*done[0].name, &*done[1].name), ("Bash", "Read"));
        let (slow, fast) = (done[0].duration_ms.unwrap(), done[1].duration_ms.unwrap());
        assert!(
            slow > 900 && fast < 300,
            "anthropic={anthropic}: slow={slow} ms, fast={fast} ms"
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), writer.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn serial_tool_durations_exclude_earlier_calls_on_both_protocols() {
    use super::occurrence_identity_tests::*;

    for anthropic in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        // Write forces a batch boundary on each side. ToolLoad runs inline
        // during dispatch, whereas Bash and Write are prepared builtins.
        let calls = [
            ("slow", "Bash", json!({"command":"sleep 1", "shell":"bash"})),
            (
                "write",
                "Write",
                json!({"file_path":"marker", "content":"written"}),
            ),
            ("load", "ToolLoad", json!({"names":["Read"]})),
        ];
        let responses = if anthropic {
            vec![anthropic_two_tool_uses(&calls), anthropic_text("DONE")]
        } else {
            vec![openai_two_tool_calls(&calls), openai_text("DONE")]
        };
        let (done, requests) = run_fixture_in(temp.path(), anthropic, responses).await;
        assert_eq!(
            result_ids(&requests[1], anthropic),
            ["slow", "write", "load"]
        );
        assert_eq!(
            std::fs::read_to_string(temp.path().join("marker")).unwrap(),
            "written"
        );
        let durations: Vec<_> = done.iter().map(|call| call.duration_ms.unwrap()).collect();
        assert!(
            matches!(durations.as_slice(), [slow, write, load] if *slow > 900 && *write < 300 && *load < 300),
            "anthropic={anthropic}: {durations:?} ms"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn bash_commands_overlap_in_separate_directories_and_keep_failed_rows() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut engine = executor(root.path());
    std::fs::create_dir(root.path().join("sub")).unwrap();
    let args = json!({"shell":"bash","commands":[
        {"cwd":"sub", "command":"touch a; for i in {1..150}; do if test -e ../b; then pwd; exit 0; fi; sleep .02; done; exit 6"},
        {"command":"touch b; for i in {1..150}; do if test -e sub/a; then cd sub; exit 7; fi; sleep .02; done; exit 6"},
        {"cwd":"absent","command":"touch never"}
    ]});
    let (_, out, failed) = engine.execute_tool_call("Bash", &args, "group").await;
    assert!(!failed, "{out}");
    let value: Value = serde_json::from_str(&out).unwrap();
    let rows = &value["results"];
    assert_eq!(value["failed"], 2, "{value}");
    assert!(rows[0]["stdout"]
        .as_str()
        .unwrap()
        .trim_end()
        .ends_with("/sub"));
    assert_eq!(rows[1]["exit_code"], 7, "{value}");
    assert!(rows[2]["error"].is_string());
    assert!(rows
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["duration_ms"].is_number()));
    assert!(!root.path().join("never").exists());
    assert_eq!(engine.shell_result_cwd(), root.path().to_string_lossy());
}

#[tokio::test(start_paused = true)]
async fn unanswered_question_blocks_the_next_batch_until_reply_or_host_timeout() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    for durable in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let mut engine = executor(root.path());
        let (tx, mut events) = mpsc::channel(16);
        engine.event_tx = tx;
        engine.durable_user_input = durable;
        let waiters = engine.get_answer_waiters();
        let task = tokio::spawn(async move {
            let question =
                json!({"question":"Proceed?","options":[{"label":"Yes"},{"label":"No"}]});
            let concurrent = engine.is_concurrency_safe("AskUserQuestion", &question);
            let calls = [
                call("ask", "AskUserQuestion", question, concurrent),
                call("read", "Read", json!({"file_path":"next"}), true),
            ];
            let batches = tool_batches(&calls);
            assert_eq!(batches.len(), 2);
            engine.execute_tool_batch(batches[0]).await.remove(0)
        });
        let EngineEvent::AskUser { request_id, .. } = events.recv().await.unwrap() else {
            panic!("Missing question");
        };
        tokio::time::advance(Duration::from_secs(301)).await;
        tokio::task::yield_now().await;
        if durable {
            assert!(!task.is_finished());
            let sender = waiters.lock().await.remove(&request_id).unwrap();
            sender.send("Yes".into()).unwrap();
        }
        let (_, output, failed) = task.await.unwrap();
        assert_eq!(failed, !durable, "{output}");
        let result: Value = serde_json::from_str(&output).unwrap();
        if durable {
            assert_eq!(result["answers"]["Proceed?"], "Yes");
        } else {
            assert_eq!(result["content"], "User response timed out (300s)");
        }
        assert!(waiters.lock().await.is_empty());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn bash_commands_timeout_is_per_entry_with_a_shared_default() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut engine = executor(root.path());
    let args = json!({"shell":"bash", "timeout":100, "commands":[
        {"command":"sleep 2; echo too-late"},
        {"command":"sleep .3; echo finished", "timeout":5000}
    ]});
    let (actual, out, failed) = engine.execute_tool_call("Bash", &args, "timeouts").await;
    assert!(!failed, "{out}");
    assert_eq!(actual, args);
    let value: Value = serde_json::from_str(&out).unwrap();
    let rows = &value["results"];
    assert_eq!(value["failed"], 1, "{value}");
    assert_eq!(rows[0]["timed_out"], true, "{value}");
    assert_eq!(rows[1]["stdout"], "finished\n", "{value}");
}

#[tokio::test]
async fn bash_commands_check_all_shapes_first_and_enforce_per_item_policy() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut engine = executor(root.path());
    for input in [
        json!({"commands":[]}),
        json!({"command":"touch never","commands":[{"command":"pwd"}]}),
        json!({"commands":[{"command":"touch never"},{"command":"ls","detach":true}]}),
        json!({"commands":[{"command":"touch never"},{"command":"ls","timeout":0}]}),
        json!({"commands":[{"command":"touch never"},{"command":"ls","timeout":600001}]}),
        json!({"commands":[{"command":"touch never"},{"command":"ls","timeout":"100"}]}),
        json!({"commands":[{"command":"touch never"}],"run_in_background":true}),
    ] {
        let (_, _, failed) = engine.execute_tool_call("Bash", &input, "invalid").await;
        assert!(failed, "{input}");
    }
    engine.read_only_shell = true;
    let input = json!({"commands":[{"command":"pwd"},{"command":"touch never"}]});
    let (_, out, _) = engine.execute_tool_call("Bash", &input, "policy").await;
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["results"][0]["ok"], true, "{out}");
    assert_eq!(value["results"][1]["ok"], false, "{out}");
    assert!(!root.path().join("never").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_batch_runs_together_with_hooks_and_ordered_results() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join(".claude")).unwrap();
    let hook = json!({"type":"command","shell":"sh","command":"cat >> hooks.jsonl; echo >> hooks.jsonl","timeout":10});
    std::fs::write(
        temp.path().join(".claude/settings.json"),
        json!({"hooks":{"PreToolUse":[{"matcher":"^Bash$","hooks":[hook]}],"PostToolUse":[{"matcher":"^Bash$","hooks":[hook]}]}}).to_string(),
    )
    .unwrap();
    let hooks =
        crate::services::tool_hooks::HookRunner::load(&temp.path().join("data"), temp.path())
            .unwrap();
    let mut executor = executor(temp.path()).with_hooks(hooks);
    // Each command waits for the other's marker, so they only both finish when they overlap.
    let rendezvous = |own: &str, other: &str| json!({"command": format!("touch {own}.ready; for i in $(seq 200); do [ -f {other}.ready ] && echo {own}-done && exit 0; sleep 0.05; done; exit 1")});
    let calls = [
        call("first", "Bash", rendezvous("a", "b"), true),
        call("second", "Bash", rendezvous("b", "a"), true),
    ];
    let results = executor.execute_tool_batch(&calls).await;
    assert_eq!(results.len(), 2);
    assert!(
        !results[0].2 && results[0].1.contains("a-done"),
        "{}",
        results[0].1
    );
    assert!(
        !results[1].2 && results[1].1.contains("b-done"),
        "{}",
        results[1].1
    );
    let events: Vec<Value> = std::fs::read_to_string(temp.path().join("hooks.jsonl"))
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let seen: Vec<_> = events
        .iter()
        .map(|event| {
            format!(
                "{}:{}",
                event["hook_event_name"].as_str().unwrap(),
                event["tool_use_id"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            "PreToolUse:first",
            "PreToolUse:second",
            "PostToolUse:first",
            "PostToolUse:second"
        ]
    );
}

#[tokio::test]
async fn image_reads_preserve_content_with_legacy_text_only_metadata() {
    crate::config::OrchestrationConfig::init_global().unwrap();
    let temp = tempfile::tempdir().unwrap();
    image::RgbImage::new(1, 1)
        .save(temp.path().join("a.png"))
        .unwrap();
    let mut executor = executor(temp.path());
    let (_, output, failed) = executor
        .execute_tool_call("Read", &json!({"file_path":"a.png"}), "read-image")
        .await;
    assert!(!failed, "{output}");
    let results = executor
        .execute_tool_batch(&[
            call("image-a", "Read", json!({"file_path":"a.png"}), true),
            call("image-b", "Read", json!({"file_path":"a.png"}), true),
        ])
        .await;
    assert!(results.iter().all(|result| !result.2));
    let mut value =
        json!({"content":"image", "image":{"media_type":"image/png", "data":"iVBORw0KGgo="}});
    let (_, content) = take_read_image("Read", &mut value).unwrap().unwrap();
    assert!(content.has_images());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn browser_startup_causes_reach_model_before_binding() {
    // Isolate DISPLAY and endpoint settings from other tests. No Chrome starts.
    const CHILD: &str = "DC_BROWSER_STARTUP_TEST";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DEEPSEEK_CODE_BROWSER_CDP_ENDPOINT")
            .env_remove("DEEPSEEK_CODE_BROWSER_NATIVE_HEADLESS")
            .env_remove("DEEPSEEK_CODE_BROWSER_BACKEND")
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{result:?}"
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let layout = crate::data_layout::DataLayout::from_root(root);
    let state = layout.state_dir("browser-native");
    let mut engine = executor(root)
        .with_search_config_path(layout.config_file("settings.json"))
        .with_goal_state(Arc::new(
            crate::db::session_store::Stores::open(root).unwrap(),
        ))
        .with_vault_frontend(true);
    let (tx, _rx) = mpsc::channel(64);
    engine.event_tx = tx;
    let profile = state.join("profiles/test");
    std::fs::create_dir_all(&profile).unwrap();
    let pid = std::process::id();
    let lock = profile.join("SingletonLock");
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    std::os::unix::fs::symlink(format!("{}-{pid}", host.trim()), &lock).unwrap();
    for (mut input, display, busy, cli) in [
        (json!({}), true, false, false),
        (json!({"profile":"test","display":":1"}), false, true, false),
        (json!({"profile":"test"}), true, true, false),
        (json!({"session":"missing"}), false, false, true),
    ] {
        input["code"] = json!("return await page.title()");
        input["output"] = json!("compact");
        let result = engine
            .run_builtin("Browser", &input, "open", root.to_str().unwrap(), true)
            .await;
        let (text, failed) = engine.finish_builtin("Browser", &input, "open", result);
        assert!(failed, "{text}");
        let (cause, _) = text
            .split_once("Task binding:")
            .unwrap_or_else(|| panic!("{text}"));
        assert_eq!(cause.contains("No display is available"), display, "{text}");
        assert_eq!(cause.contains("PROFILE_BUSY"), busy, "{text}");
        assert_eq!(cause.contains("SESSION_NOT_RUNNING"), cli, "{text}");
        if busy {
            assert!(
                cause.contains(&format!("process {pid}")) && cause.contains("Ask the user"),
                "{text}"
            );
        }
    }
    assert!(lock.is_symlink());
    use deepseek_code_vault::{Entry, Fields, Vault, Zeroizing};
    let vault = Vault::open(root).unwrap();
    vault.initialize(Some("fixture passphrase")).unwrap();
    let secret = "fixture-native-secret";
    vault
        .save(
            &Entry {
                name: "login".into(),
                fields: vec!["token".into()],
                enabled: true,
                ..Entry::default()
            },
            &Fields::from([("token".into(), Zeroizing::new(secret.to_owned()))]),
        )
        .unwrap();
    let input = json!({"profile":"test", "code":"return browserUse.args.t", "args":{"t":"vault://login/token", "value":"private-fixture"}});
    let result = engine
        .run_builtin("Browser", &input, "vault", root.to_str().unwrap(), true)
        .await;
    let (text, failed) = engine.finish_builtin("Browser", &input, "vault", result);
    assert!(failed && text.contains("withheld"), "{text}");
    assert!(
        !text.contains("private-fixture")
            && !text.contains("login/token")
            && !text.contains("PROFILE_BUSY")
    );
    let input = json!({"ensure_page":false, "code":"throw new Error(browserUse.args.t)", "args":input["args"]});
    let result = engine
        .run_builtin("Browser", &input, "throw", root.to_str().unwrap(), true)
        .await;
    let (text, failed) = engine.finish_builtin("Browser", &input, "throw", result);
    assert!(
        failed
            && text.contains("message is withheld")
            && !text.contains(secret)
            && !text.contains("private-fixture")
    );
}

#[tokio::test]
async fn browser_screenshot_attaches_image_without_requiring_read() {
    // What the Browser tool returns with attach_images: its text and the
    // call's own screenshots.
    let mut value = json!({"content":"OK","__browser_images":[{"type":"image","mimeType":"image/png","data":"iVBORw0KGgo="}]});
    let (text, content) = take_read_image("Browser", &mut value).unwrap().unwrap();
    assert!(text.contains("OK") && !text.contains("iVBOR"));
    assert_eq!(content.openai_text(), text);
    assert!(content.has_images());
    let parts = content.openai_images("shot");
    assert_eq!(parts.len(), 2);
    assert!(parts[1]["image_url"]["url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,iVBOR"));
    assert!(value.get("__browser_images").is_none());
}

#[test]
fn computer_use_screenshot_attaches_image_without_requiring_read() {
    let temp = tempfile::tempdir().unwrap();
    let screenshot = temp.path().join("shot.jpg");
    let jpeg_bytes = b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00\xff\xd9";
    std::fs::write(&screenshot, jpeg_bytes).unwrap();

    let mut value = json!({
        "success": true,
        "action": "Screenshot",
        "screenshot_path": screenshot.to_string_lossy(),
        "mime_type": "image/jpeg",
        "error": null,
        "duration_ms": 0
    });
    // The model sees the plain-text summary; the image rides alongside it.
    let expected_text = format!("Screenshot completed\nscreenshot: {}", screenshot.display());
    let (text, content) = take_read_image("computer_use", &mut value).unwrap().unwrap();
    assert_eq!(text, expected_text);
    assert_eq!(content.openai_text(), expected_text);
    assert!(content.has_images());

    let parts = content.openai_images("call-shot");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["text"], "Image content from tool result call-shot:");
    let url = parts[1]["image_url"]["url"].as_str().unwrap();
    assert!(url.starts_with("data:image/jpeg;base64,"));

    let (text, content) = take_read_image("cua_js", &mut value).unwrap().unwrap();
    assert_eq!(text, format!("[screenshot: {}]", screenshot.display()));
    assert_eq!(content.openai_text(), text);
    assert!(content.has_images());

    let mut executor = executor(temp.path());
    let (output, failed) = executor.finish_builtin(
        "computer_use",
        &json!({"action_type": "Screenshot"}),
        "call-shot",
        Ok(value),
    );
    assert!(!failed);
    assert_eq!(output, expected_text);
    let stored = executor.mcp_outputs.remove("call-shot").unwrap();
    assert!(stored.has_images());
    assert_eq!(stored.openai_images("call-shot").len(), 2);

    let mut no_screenshot = json!({
        "success": true,
        "action": "TypeText",
        "screenshot_path": null,
        "mime_type": null,
        "error": null,
        "duration_ms": 1
    });
    assert!(take_read_image("computer_use", &mut no_screenshot).is_none());

    let mut failed_shot = json!({
        "success": false,
        "action": "Screenshot",
        "screenshot_path": screenshot.to_string_lossy(),
        "mime_type": "image/jpeg",
        "error": "failed",
        "duration_ms": 1
    });
    assert!(take_read_image("computer_use", &mut failed_shot).is_none());
}

#[tokio::test]
async fn files_read_in_a_batch_can_be_edited_afterwards() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("a.txt"), "alpha").unwrap();
    std::fs::write(temp.path().join("b.txt"), "beta").unwrap();
    let mut executor =
        executor(temp.path()).with_search_config_path(temp.path().join("settings.json"));
    let reads = [
        call("read-a", "Read", json!({"file_path":"a.txt"}), true),
        call("read-b", "Read", json!({"file_path":"b.txt"}), true),
    ];
    let results = executor.execute_tool_batch(&reads).await;
    assert!(results[0].1.contains("alpha") && results[1].1.contains("beta"));
    assert!(results.iter().all(|result| !result.2));
    let (_, output, failed) = executor
        .execute_tool_call(
            "Edit",
            &json!({"file_path":"b.txt","old_string":"beta","new_string":"gamma"}),
            "edit-b",
        )
        .await;
    assert!(!failed, "{output}");
    assert_eq!(
        std::fs::read_to_string(temp.path().join("b.txt")).unwrap(),
        "gamma"
    );
}
