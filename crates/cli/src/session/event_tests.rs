#[test]
fn questions_show_headers_descriptions_previews_and_take_several_numbers() {
    let options = vec!["Tabs".to_owned(), "Spaces".to_owned(), "Mixed".to_owned()];
    let input = serde_json::json!({"header":"Indent","multiSelect":true,"options":[{"label":"Tabs","description":"One tab per level","preview":"fn a() {\n\tb();\n}"},{"label":"Spaces","description":"Four spaces"},{"label":"Mixed"}]});
    let prompt = super::question_prompt("Which indentation?", &options, &input);
    assert!(prompt.starts_with("[Indent] Which indentation?\n1. Tabs \u{2014} One tab per level\n     \u{2502} fn a() {\n"));
    assert!(prompt.contains("2. Spaces \u{2014} Four spaces\n3. Mixed\n(Choose one or more"));
    assert_eq!(super::chosen_options("1, 3", &options, true), "Tabs, Mixed");
    assert_eq!(super::chosen_options("1, 3", &options, false), "1, 3");
    assert_eq!(super::chosen_options("2", &options, false), "Spaces");
    assert_eq!(super::chosen_options("my own", &options, true), "my own");
    assert_eq!(super::chosen_options("9", &options, false), "9");
}

#[test]
fn only_plain_text_is_read_by_the_running_turn() {
    assert!(super::queues_mid_turn("Also end with BANANA"));
    for waits in ["/compact", "!ls", "# note", "   "] {
        assert!(!super::queues_mid_turn(waits), "{waits}");
    }
    // A pasted document is a prompt even when it opens with a heading.
    assert!(super::queues_mid_turn(
        "# Skill: codegraph\nUse it first.\n\nFix the search"
    ));
}

use super::*;

#[test]
fn shift_tab_cycles_like_the_reference_cli() {
    let cycle = |bypass| {
        let mut mode = "ask";
        (0..5)
            .map(|_| {
                mode = super::next_mode(mode, bypass);
                mode
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        cycle(false),
        ["accept-edits", "plan", "auto", "ask", "accept-edits"]
    );
    assert_eq!(
        cycle(true),
        ["accept-edits", "plan", "bypass", "auto", "ask"]
    );
}

#[test]
fn launch_flags_choose_bypass_and_keep_it_in_the_cycle() {
    let parse = |args: &[&str]| {
        let mut cli =
            Cli::try_parse_with_mode_source(std::iter::once("dcl").chain(args.iter().copied()))
                .unwrap();
        cli.normalize();
        cli
    };
    let full = parse(&["--full-access"]);
    assert!(
        matches!(full.permission_mode, crate::args::PermissionModeArg::Bypass)
            && full.allow_dangerously_skip_permissions
    );
    let skip = parse(&["--dangerously-skip-permissions"]);
    assert!(skip.allow_dangerously_skip_permissions && !skip.full_access);
    // A worker job keeps the mode in use alongside --full-access.
    let worker = parse(&[
        "--permission-mode",
        "plan",
        "--full-access",
        "--allow-dangerously-skip-permissions",
    ]);
    assert!(
        matches!(worker.permission_mode, crate::args::PermissionModeArg::Plan)
            && worker.full_access
    );
    let default = parse(&[]);
    assert!(default.allow_dangerously_skip_permissions && !default.full_access);
    assert!(matches!(
        default.permission_mode,
        crate::args::PermissionModeArg::Auto
    ));
    assert_eq!(
        next_mode("plan", default.allow_dangerously_skip_permissions),
        "bypass"
    );
}
#[test]
fn duplicate_pipeline_completion_does_not_hide_distinct_results() {
    let saved = vec![message_repo::ToolCallRow {
        id: "read-1".into(),
        message_id: String::new(),
        name: "Read".into(),
        input: Some(json!({"file_path":"a.txt"}).to_string()),
        output: Some("contents".into()),
        is_error: false,
        sort_order: 0,
    }];
    let result =
        |id: &str, path: &str, output: &str, is_error| EngineEvent::PipelineToolResult {
            tool_use_id: id.into(),
            tool_name: "Read".into(),
            tool_input: json!({"file_path":path}),
            output: output.into(),
            is_error,
            completed_count: 1,
            total_count: 1,
        };
    assert!(duplicate_tool_result(
        &result("read-1", "a.txt", "contents", false),
        &saved
    ));
    assert!(!duplicate_tool_result(
        &result("read-2", "a.txt", "contents", false),
        &saved
    ));
    assert!(!duplicate_tool_result(
        &result("read-1", "b.txt", "contents", false),
        &saved
    ));
    assert!(!duplicate_tool_result(
        &result("read-1", "a.txt", "changed", false),
        &saved
    ));
    assert!(!duplicate_tool_result(
        &result("read-1", "a.txt", "contents", true),
        &saved
    ));
    assert!(!duplicate_tool_result(
        &EngineEvent::Text("contents".into()),
        &saved
    ));
}

#[test]
fn tool_result_json_carries_the_authoritative_input() {
    let done = EngineEvent::ToolUseDone {
        tool_use_id: "inv-scope-1".into(),
        tool_name: "Bash".into(),
        tool_input: json!({"command":"printf 'hello'"}),
        output: "hello".into(),
        is_error: false,
    };
    let value = super::event_json(&done).unwrap();
    assert_eq!(value["type"], "tool_result");
    assert_eq!(value["id"], "inv-scope-1");
    assert_eq!(value["input"]["command"], "printf 'hello'");
    // The worker frontend reads `input` from this exact JSON transport.
    assert_eq!(value["input"], json!({"command":"printf 'hello'"}));
    let pipeline = EngineEvent::PipelineToolResult {
        tool_use_id: "inv-scope-2".into(),
        tool_name: "Read".into(),
        tool_input: json!({"file_path":"file.txt"}),
        output: "content".into(),
        is_error: false,
        completed_count: 1,
        total_count: 1,
    };
    assert_eq!(
        super::event_json(&pipeline).unwrap()["input"]["file_path"],
        "file.txt"
    );
}

#[tokio::test]
async fn router_permissions_survive_observer_resume_and_role_change() -> Result<()> {
    use deepseek_code_core::permissions::manager::RouterPolicy;
    use deepseek_code_core::services::permission_updates::Updates;
    let root = tempfile::tempdir()?;
    let paths = RuntimePaths::new(root.path().join("data"))?;
    let selection = || {
        Selection {
        providers: vec![serde_json::from_value(json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"unused","api_format":"openai","enabled":true,"models":[{"id":"fixture","name":"Fixture","enabled":true,"supports_web_search":false,"supports_vision":false}]})).unwrap()],
        provider_id:"fixture".into(), model:"fixture".into(),
    }
    };
    let flags = Cli::try_parse_with_mode_source(["dcl", "--disallowed-tools", "Bash"])?;
    let owner = Session::open(&flags, &paths, selection(), None).await?;
    owner.activate_router_policy()?;
    deepseek_code_core::super_agent::role::set(
        &owner.store.db,
        &owner.id,
        deepseek_code_core::super_agent::Role::Router,
    )?;
    let shard = owner.selected_session()?;
    let lease = Arc::new(shard.acquire_execution()?);
    owner.permissions.own_router_policy(&shard, &lease)?;
    let updates = Updates::new(owner.permissions.clone(), owner.id.clone());
    updates.apply(&json!([{"type":"addRules","destination":"session","behavior":"deny","rules":[{"toolName":"Read"}]},
        {"type":"setMode","destination":"session","mode":"plan"}]))?;
    let published = RouterPolicy::read(&shard)?.unwrap();
    let plain = Cli::try_parse_with_mode_source(["dcl"])?;
    let observer = Session::open(&plain, &paths, selection(), Some(&owner.id)).await?;
    assert_eq!(RouterPolicy::read(&shard)?.as_ref(), Some(&published));
    assert!(observer.set_permission_mode("accept-edits").await.is_err());
    assert_eq!(observer.permission_mode(), "plan");
    observer.close().await?;
    drop(lease);
    let next = Session::open(&plain, &paths, selection(), Some(&owner.id)).await?;
    next.apply_settings_permissions(&plain)?;
    next.permissions
        .own_router_policy(&shard, &Arc::new(shard.acquire_execution()?))?;
    assert_eq!(RouterPolicy::read(&shard)?.as_ref(), Some(&published));
    for name in ["Bash", "Read"] {
        let call = deepseek_code_core::permissions::PermissionContext {
            tool_name: name.into(),
            tool_input: json!({}),
            conversation_id: next.id.clone(),
            workspace_path: None,
            user_id: None,
            mcp_read_only: false,
        };
        assert!(matches!(
            next.permissions.check_permission(&call),
            deepseek_code_core::permissions::PermissionResult::Denied(_)
        ));
    }
    next.close().await?;
    deepseek_code_core::super_agent::role::set(
        &owner.store.db,
        &owner.id,
        deepseek_code_core::super_agent::Role::Agent,
    )?;
    let agent = Session::open(&plain, &paths, selection(), Some(&owner.id)).await?;
    Updates::new(agent.permissions.clone(), agent.id.clone()).apply(
        &json!([{"type":"addRules","destination":"session","behavior":"deny","rules":[{"toolName":"Glob"}]}]),
    )?;
    agent.activate_router_policy()?;
    for tool in ["Bash", "Read", "Glob"] {
        let call = deepseek_code_core::permissions::PermissionContext {
            tool_name: tool.into(),
            tool_input: json!({}),
            conversation_id: agent.id.clone(),
            workspace_path: None,
            user_id: None,
            mcp_read_only: false,
        };
        assert!(
            matches!(
                agent.permissions.check_permission(&call),
                deepseek_code_core::permissions::PermissionResult::Denied(_)
            ),
            "{tool}"
        );
    }
    agent.close().await?;
    owner.close().await
}

#[tokio::test]
async fn persisted_permission_mode_restores_unless_explicit_cli_overrides() {
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let selection = || {
        Selection {
        providers: vec![serde_json::from_value(json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"unused","api_format":"openai","enabled":true,"models":[{"id":"fixture","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]})).unwrap()],
        provider_id:"fixture".into(), model:"fixture".into(),
    }
    };
    let cli = Cli::try_parse_with_mode_source(["dcl"]).unwrap();
    let first = Session::open(&cli, &paths, selection(), None)
        .await
        .unwrap();
    first.set_permission_mode("plan").await.unwrap();
    let saved = first.id.clone();
    first.close().await.unwrap();
    let resumed = Session::open(&cli, &paths, selection(), Some(&saved))
        .await
        .unwrap();
    assert_eq!(resumed.permission_mode(), "plan");
    resumed.set_permission_mode("dontAsk").await.unwrap();
    resumed.set_permission_mode("auto").await.unwrap();
    assert_eq!(resumed.permission_mode(), "auto");
    resumed.set_permission_mode("dontAsk").await.unwrap();
    assert_eq!(resumed.permission_mode(), "dont-ask");
    resumed.close().await.unwrap();
    let restored = Session::open(&cli, &paths, selection(), Some(&saved))
        .await
        .unwrap();
    assert_eq!(restored.permission_mode(), "dont-ask");
    restored.cycle_permission_mode().await.unwrap();
    assert_eq!(restored.permission_mode(), "ask");
    restored.close().await.unwrap();
    let explicit =
        Cli::try_parse_with_mode_source(["dcl", "--permission-mode", "ask"]).unwrap();
    let overridden = Session::open(&explicit, &paths, selection(), Some(&saved))
        .await
        .unwrap();
    assert_eq!(overridden.permission_mode(), "ask");
    // Ordinary launches can select bypass without acquiring Full Access.
    overridden.set_permission_mode("bypass").await.unwrap();
    assert_eq!(overridden.permission_mode(), "bypass");
    assert!(!overridden.full_access);
    overridden.close().await.unwrap();
    let explicit = Cli::try_parse_with_mode_source([
        "dcl",
        "--permission-mode",
        "ask",
        "--allow-dangerously-skip-permissions",
    ])
    .unwrap();
    let overridden = Session::open(&explicit, &paths, selection(), Some(&saved))
        .await
        .unwrap();
    overridden.set_permission_mode("bypass").await.unwrap();
    overridden.close().await.unwrap();
    let safe_resume = Session::open(&cli, &paths, selection(), Some(&saved))
        .await
        .unwrap();
    assert_eq!(safe_resume.permission_mode(), "auto");
    safe_resume.close().await.unwrap();
}

#[tokio::test]
async fn plan_command_displays_saved_document_without_leaving_plan_mode() {
    use clap::Parser;
    let directory = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(directory.path().join("data")).unwrap();
    let provider = serde_json::from_value(json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"unused","api_format":"openai","enabled":true,"models":[{"id":"fixture-model","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]})).unwrap();
    let selection = Selection {
        providers: vec![provider],
        provider_id: "fixture".into(),
        model: "fixture-model".into(),
    };
    let cli = Cli::parse_from(["dcl", "--print", "--permission-mode", "bypass"]);
    let mut session = Session::open(&cli, &paths, selection, None).await.unwrap();
    crate::extended_commands::handle("/plan", "", &paths, &mut session)
        .await
        .unwrap();
    assert_eq!(session.permission_mode(), "plan");
    deepseek_code_core::services::plans::save(
        &paths.data_dir,
        &session.id,
        "# Plan\nUTF-8 检查",
    )
    .unwrap();
    crate::extended_commands::handle("/plan", "", &paths, &mut session)
        .await
        .unwrap();
    assert_eq!(session.permission_mode(), "plan");
    // Tool-driven state changes must be reflected in UI and worker arguments.
    session.permissions.set_mode(PermissionMode::AskPermissions);
    assert_eq!(session.permission_mode(), "ask");
    crate::extended_commands::handle("/plan", "show", &paths, &mut session)
        .await
        .unwrap();
    assert_eq!(session.permission_mode(), "ask");
    let task = crate::extended_commands::plan_task("  add a cache  ", &paths, &mut session)
        .await
        .unwrap();
    assert_eq!(task.as_deref(), Some("add a cache"));
    assert_eq!(session.permission_mode(), "plan");
    // Already planning: the description is reported, never submitted twice.
    assert!(
        crate::extended_commands::plan_task("other task", &paths, &mut session)
            .await
            .unwrap()
            .is_none()
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn resume_another_provider_and_sdk_agent_use_current_transport() {
    use clap::Parser;
    use deepseek_code_core::native_engine::provider_manager::Provider;

    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
    let provider = |id: &str, port, key: &str| -> Provider {
        serde_json::from_value(json!({
            "id": id, "name": id, "enabled": true, "base_url": format!("http://127.0.0.1:{port}"),
            "api_format":"openai", "api_key": key,
            "models":[{"id":"m","name":"m","enabled":true,"supports_web_search":false}]
        })).unwrap()
    };
    let a = provider("a", 1, "a-key");
    let b = provider("b", 2, "b-key");
    let mut session = Session::open(
        &Cli::parse_from(["dcl", "-p"]),
        &paths,
        Selection {
            provider_id: "a".into(),
            model: "m".into(),
            providers: vec![a.clone(), b],
        },
        None,
    )
    .await
    .unwrap();
    let agent = session.sdk_agent_model("b::m[1m]").await.unwrap();
    let target = session.store.create(dir.path(), "m", "b").unwrap();
    let rotated = provider("b", 3, "rotated-key");
    deepseek_code_core::data_layout::write_config_file(
        paths.layout().config_file("providers.json"),
        serde_json::to_vec(&[a.clone(), rotated.clone()]).unwrap(),
    )
    .unwrap();
    session.resume_saved(&paths, &target).await.unwrap();
    assert!(session
        .selected_provider()
        .await
        .unwrap()
        .provider
        .same_transport(&rotated));
    let bound = agent.resolve(&*session.providers.lock().await).unwrap();
    assert!(bound.provider.same_transport(&rotated));
    assert_eq!(bound.model.context_window, Some(1_000_000));
    let another = session.store.create(dir.path(), "m", "b").unwrap();
    let rotated_again = provider("b", 4, "new-saved-key");
    deepseek_code_core::data_layout::write_config_file(
        paths.layout().config_file("providers.json"),
        serde_json::to_vec(&[&a, &rotated_again]).unwrap(),
    )
    .unwrap();
    session.resume_saved(&paths, &another).await.unwrap();
    assert!(session
        .selected_provider()
        .await
        .unwrap()
        .provider
        .same_transport(&rotated_again));

    // An explicit endpoint owned by b survives a same-provider resume. Its
    // key comes from the named variable; a saved key is never sent to it.
    let startup =
        Cli::parse_from(["dcl", "--base-url", "http://127.0.0.1:5", "--api-key-env", "PATH"]);
    let current = session.binding_state();
    let mut providers = current.providers.clone();
    providers.iter_mut().find(|p| p.id == "b").unwrap().base_url = startup.base_url.clone().unwrap();
    session.switch(&paths, Selection { providers, provider_id: "b".into(), model: current.model.clone() }).await.unwrap();
    session.startup_provider = Some(crate::config::StartupProvider::new("b", &startup));
    session.resume_saved(&paths, &target).await.unwrap();
    let selected = session.selected_provider().await.unwrap().provider;
    assert_eq!(selected.base_url, "http://127.0.0.1:5");
    assert_eq!(selected.api_key, std::env::var("PATH").unwrap());
    session
        .switch(
            &paths,
            Selection {
                provider_id: "a".into(),
                model: "m".into(),
                providers: vec![a],
            },
        )
        .await
        .unwrap();
    assert!(agent.resolve(&*session.providers.lock().await).is_err());
}

#[tokio::test]
async fn context_suffix_survives_session_switch_resume_and_worker_snapshot() {
    use clap::Parser;
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
    let provider=serde_json::from_value(json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"fixture-only","api_format":"openai","enabled":true,"models":[{"id":"flash","name":"Flash","enabled":true,"supports_vision":false,"supports_web_search":false,"context_window":128000}]})).unwrap();
    let selection = Selection {
        providers: vec![provider],
        provider_id: "fixture".into(),
        model: "flash[1m]".into(),
    };
    let cli = Cli::parse_from(["dcl", "--print"]);
    let mut session = Session::open(&cli, &paths, selection, None).await.unwrap();
    assert_eq!(session.context_window().await, Some(1_000_000));
    assert_eq!(session.binding_state().model, "flash[1m]");
    let resolved = session.selected_provider().await.unwrap();
    assert_eq!(resolved.model.id, "flash");
    let env = crate::background_commands::worker_environment(false, &resolved).unwrap();
    let snapshot: Value = serde_json::from_str(
        &env.iter()
            .find(|(key, _)| key == "DEEPSEEK_CODE_WORKER_MODEL")
            .unwrap()
            .1,
    )
    .unwrap();
    assert_eq!(snapshot["id"], "flash");
    assert_eq!(snapshot["context_window"], 1_000_000);
    let saved = session.id.clone();
    session.sdk_set_model("flash").await.unwrap();
    assert_eq!(session.context_window().await, Some(128000));
    session.sdk_set_model("flash[1m]").await.unwrap();
    assert_eq!(session.binding_state().model, "flash[1m]");
    session.resume_saved(&paths, &saved).await.unwrap();
    assert_eq!(session.context_window().await, Some(1_000_000));
    assert_eq!(
        session.store.resume(&saved).unwrap().model.as_deref(),
        Some("flash[1m]")
    );
}

/// A second top-level turn for the same session must be rejected at
/// admission, before it creates a turn record or sends a model request,
/// even when both turns live in one process as separate Session objects.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_top_level_turn_is_rejected_before_any_record_or_request() {
    use clap::Parser;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    #[derive(Clone)]
    struct Gate {
        streams: Arc<AtomicUsize>,
        release: Arc<tokio::sync::Semaphore>,
    }
    let directory = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(directory.path().join("data")).unwrap();
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let gate = Gate {
        streams: Arc::default(),
        release: Arc::new(tokio::sync::Semaphore::new(0)),
    };
    let state = gate.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let state = state.clone();
            async move {
                if body["stream"] == true {
                    state.streams.fetch_add(1, Ordering::SeqCst);
                    // Held until the test has proved the second turn was rejected.
                    let _permit = state.release.acquire().await.unwrap();
                }
                (
                    [("content-type", "text/event-stream")],
                    "data: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let provider_json = json!({"id":"fixture","name":"Fixture","base_url":format!("http://{address}/v1"),"api_key":"fixture-only","api_format":"openai","enabled":true,"web_search_strategy":null,"models":[{"id":"fixture-model","name":"Fixture","enabled":true,"max_tokens":64,"supports_vision":false,"supports_web_search":false}]});
    let cli = Cli::try_parse_from(["dcl", "--print"]).unwrap();
    let first = Session::open(
        &cli,
        &paths,
        Selection {
            providers: vec![serde_json::from_value(provider_json.clone()).unwrap()],
            provider_id: "fixture".into(),
            model: "fixture-model".into(),
        },
        None,
    )
    .await
    .unwrap();
    let id = first.id.clone();
    // A separate Session object for the same saved session, as a second
    // top-level caller inside this process.
    let second = Session::open(
        &cli,
        &paths,
        Selection {
            providers: vec![serde_json::from_value(provider_json.clone()).unwrap()],
            provider_id: "fixture".into(),
            model: "fixture-model".into(),
        },
        Some(&id),
    )
    .await
    .unwrap();
    let cli_first = Cli::try_parse_from(["dcl", "--print"]).unwrap();
    let mut blocked = Some(first);
    let turn = tokio::spawn(async move {
        blocked
            .as_mut()
            .unwrap()
            .run_turn(
                &cli_first,
                "first task",
                &mut None,
                super::TurnOrigin::User("first task"),
            )
            .await
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while gate.streams.load(Ordering::SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the first turn never reached the provider"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let turn_count = || {
        second
            .store
            .db
            .shard_sql(&id, |conn| -> Result<i64> {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM deepseek_code_execution_turns WHERE conversation_id=?1",
                    [&id],
                    |row| row.get(0),
                )?)
            })
            .unwrap()
            .unwrap()
    };
    let turns_before = turn_count();
    assert!(
        crate::observe::execution_lease_active(&second).unwrap(),
        "the observer must see the lease held by the running turn"
    );
    let error = second
        .run_turn(
            &cli,
            "second task",
            &mut None,
            super::TurnOrigin::User("second task"),
        )
        .await
        .expect_err("a concurrent top-level turn must be rejected");
    let text = format!("{error:#}");
    assert!(
        text.contains("already executing") || text.contains("still running in another process"),
        "unexpected rejection: {text}"
    );
    assert!(!text.contains("lock acquisition failed"), "{text}");
    assert_eq!(
        gate.streams.load(Ordering::SeqCst),
        1,
        "the rejected turn must not request the model"
    );
    let turns_after = turn_count();
    assert_eq!(
        turns_before, turns_after,
        "the rejected turn must not create a turn record"
    );
    assert!(
        !second.store.db.pending_input(&id, |text| {
            text == "second task"
        })
        .unwrap(),
        "the rejected turn persisted its input"
    );
    gate.release.add_permits(1);
    turn.await.unwrap().unwrap();
    // The rejected turn never owned the session; the admitted one released
    // it when it returned.
    second.store.db.open_session(&id).unwrap().acquire_execution().expect("the session is free after the admitted turn");
    second.close().await.unwrap();
    server.abort();
}

/// Rapid sequential turns must each run exactly once and release the
/// session before the next one starts: no turn races the executor's tail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rapid_sequential_turns_each_run_once_and_release_the_session() {
    use clap::Parser;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    let directory = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(directory.path().join("data")).unwrap();
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let streams = Arc::new(AtomicUsize::new(0));
    let state = streams.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let state = state.clone();
            async move {
                if body["stream"] == true {
                    state.fetch_add(1, Ordering::SeqCst);
                }
                (
                    [("content-type", "text/event-stream")],
                    "data: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let provider = serde_json::from_value(json!({"id":"fixture","name":"Fixture","base_url":format!("http://{address}/v1"),"api_key":"fixture-only","api_format":"openai","enabled":true,"web_search_strategy":null,"models":[{"id":"fixture-model","name":"Fixture","enabled":true,"max_tokens":64,"supports_vision":false,"supports_web_search":false}]})).unwrap();
    let selection = Selection {
        providers: vec![provider],
        provider_id: "fixture".into(),
        model: "fixture-model".into(),
    };
    let cli = Cli::try_parse_from(["dcl", "--print"]).unwrap();
    let session = Session::open(&cli, &paths, selection, None).await.unwrap();
    let id = session.id.clone();
    for index in 0..6 {
        session
            .run_turn(
                &cli,
                &format!("task {index}"),
                &mut None,
                super::TurnOrigin::User(&format!("task {index}")),
            )
            .await
            .unwrap_or_else(|error| panic!("turn {index} failed: {error:#}"));
        // The lease is released by the completed turn itself, so the next
        // turn is admitted immediately without waiting or retrying.
        assert!(
            !deepseek_code_core::db::session_store::SessionAccess::select_session(&session.store.db,&id).unwrap().execution_active(&paths.data_dir)
            .unwrap(),
            "turn {index} returned while the session was still owned"
        );
        assert_eq!(
            streams.load(Ordering::SeqCst),
            index + 1,
            "each turn must send exactly one model request"
        );
    }
    let completed = session
        .store
        .db
        .shard_sql(&id, |conn| -> Result<i64> {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM deepseek_code_execution_turns WHERE conversation_id=?1 AND status='completed'",
                [&id],
                |row| row.get(0),
            )?)
        })
        .unwrap()
        .unwrap();
    assert_eq!(completed, 6, "every sequential turn is measured");
    session.close().await.unwrap();
    server.abort();
}

#[tokio::test]
async fn mcp_starts_on_first_engine_turn_and_is_reused_by_sdk_turns() {
    use clap::Parser;
    let directory = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(directory.path().join("data")).unwrap();
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let marker = directory.path().join("mcp-starts.txt");
    let script = directory.path().join("mcp.cjs");
    std::fs::write(&script, r#"const fs=require('fs');fs.appendFileSync(process.env.START_MARKER,'start\n');require('readline').createInterface({input:process.stdin}).on('line',line=>{const r=JSON.parse(line);if(r.id!==undefined)process.stdout.write(JSON.stringify({jsonrpc:'2.0',id:r.id,result:{protocolVersion:'2024-11-05',capabilities:{},serverInfo:{name:'fixture',version:'1'},tools:[],resources:[]}})+'\n');});"#).unwrap();
    std::fs::write(paths.data_dir.join("mcp-servers.json"), serde_json::to_vec(&json!({"mcpServers":{"fixture":{"command":"node","args":[script],"enabled":true,"env":{"START_MARKER":marker}}}})).unwrap()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route("/v1/chat/completions", axum::routing::post(|| async {
        ([ ("content-type", "text/event-stream") ], "data: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"fixture\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
    }));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let provider = serde_json::from_value(json!({"id":"fixture","name":"Fixture","base_url":format!("http://{address}/v1"),"api_key":"fixture-only","api_format":"openai","enabled":true,"web_search_strategy":null,"models":[{"id":"fixture-model","name":"Fixture","enabled":true,"max_tokens":64,"supports_vision":false,"supports_web_search":false}]})).unwrap();
    let selection = Selection {
        providers: vec![provider],
        provider_id: "fixture".into(),
        model: "fixture-model".into(),
    };
    let cli =
        Cli::try_parse_from(["dcl", "--print", "--output-format", "stream-json"]).unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let id = store
        .create(directory.path(), "fixture-model", "fixture")
        .unwrap();
    let session = Session::open(&cli, &paths, selection, Some(&id))
        .await
        .unwrap();
    assert!(
        !marker.exists(),
        "opening the foreground must not start MCP children"
    );
    let mut session = session;
    crate::sdk_operations::handle(&mut session, &json!({"subtype":"reload_plugins"}))
        .await.unwrap().unwrap();
    assert!(session.mcp_ready.get().is_none());
    assert!(
        !marker.exists(),
        "metadata refresh must not start unused MCP children"
    );
    for prompt in ["first SDK turn", "second SDK turn"] {
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            session.run_turn(&cli, prompt, &mut None, super::TurnOrigin::User(prompt)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "start\n");
    }
    // A resumed SDK session may have initialized the shared manager before
    // detaching from its previous conversation.
    session.reset_local_mcp().await.unwrap();
    session.reload_plugins().await.unwrap();
    assert!(session.mcp_ready.get().is_none());
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "start\n");
    session.close().await.unwrap();
    server.abort();
}

#[test]
fn agent_progress_summaries_are_opt_in() {
    let event = EngineEvent::AgentProgress {
        address: None,
        session_id: "child-42".into(),
        agent_type: "reviewer".into(),
        status: "running".into(),
        tool_name: Some("Read".into()),
    };
    assert_eq!(
        event_json_with(&event, true).unwrap()["summary"],
        "reviewer: running (Read)"
    );
    assert!(event_json_with(&event, false)
        .unwrap()
        .get("summary")
        .is_none());
}

#[test]
fn agent_progress_json_preserves_real_session_status() {
    let value = event_json(&EngineEvent::AgentProgress {
        address: None,
        session_id: "child-42".into(),
        agent_type: "reviewer".into(),
        status: "tool_failed".into(),
        tool_name: Some("Read".into()),
    })
    .unwrap();
    assert_eq!(
        value,
        json!({
            "type": "agent_progress", "session_id": "child-42",
            "agent_type": "reviewer", "status": "tool_failed", "tool_name": "Read"
        })
    );
}

/// Runs the isolated incarnation fixture in its own process: the fixture
/// changes the process working directory, which must not leak into the
/// shared test runner. The helper's result is this test's result.
#[cfg(target_os = "linux")]
#[test]
fn registry_resume_replaces_incarnation() {
    let dir = tempfile::tempdir().unwrap();
    let nonce = uuid::Uuid::new_v4().to_string();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "session::event_tests::lc_registry_session_workspace_helper",
            "--ignored",
            "--test-threads=1",
        ])
        .env("DCL_LC_SESSION_FIXTURE", dir.path())
        .env("DCL_LC_SESSION_NONCE", &nonce)
        .env_remove("DEEPSEEK_CODE_COORDINATION_DIR")
        .env_remove("DEEPSEEK_CODE_DATA_DIR")
        .output()
        .expect("the isolated fixture process starts");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "the isolated fixture failed: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("session::event_tests::lc_registry_session_workspace_helper")
            && stdout.contains("1 passed"),
        "the exact helper ran once: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A successful resume closes the old incarnation and publishes a fresh one
/// for the new id and workspace; a failed resume keeps the current row.
/// A workspace change is only requested for the registry worker to observe.
///
/// Infrastructure for the parent test above, never an acceptance test.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "process helper: run by registry_resume_replaces_incarnation"]
async fn lc_registry_session_workspace_helper() {
    use clap::Parser;
    use deepseek_code_core::services::local_coordination::{
        CoordinationPaths, Lifecycle, Store,
    };

    let dir = std::path::PathBuf::from(
        std::env::var_os("DCL_LC_SESSION_FIXTURE").expect("isolated fixture directory"),
    );
    assert!(
        std::env::var_os("DCL_LC_SESSION_NONCE").is_some(),
        "the fixture was started with a private nonce"
    );
    let paths = RuntimePaths::new(dir.join("data")).unwrap();
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    deepseek_code_core::data_layout::write_config_file(
        paths.layout().config_file("settings.json"),
        r#"{"localCoordination":{"enabled":true,"registry":true}}"#,
    )
    .unwrap();
    let root = dir.join("coord");
    let cli = Cli::parse_from(["dcl", "--print", "--coordination-dir", root.to_str().unwrap()]);
    let provider = serde_json::from_value(json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"unused","api_format":"openai","enabled":true,"models":[{"id":"fixture","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]})).unwrap();
    let selection = Selection {
        providers: vec![provider],
        provider_id: "fixture".into(),
        model: "fixture".into(),
    };
    let first_workspace = dir.join("first");
    let second_workspace = dir.join("second");
    let third_workspace = dir.join("third");
    for workspace in [&first_workspace, &second_workspace, &third_workspace] {
        std::fs::create_dir_all(workspace).unwrap();
    }
    let store = SessionStore::new(paths.open_database().unwrap());
    let first = store
        .create(&first_workspace, "fixture", "fixture")
        .unwrap();
    let second = store
        .create(&second_workspace, "fixture", "fixture")
        .unwrap();
    let rows = || {
        let paths = CoordinationPaths { root: root.clone() };
        Store::open_read(&paths)
            .unwrap()
            .map(|store| store.rows(100).unwrap())
            .unwrap_or_default()
    };

    let mut session = Session::open(&cli, &paths, selection, Some(&first))
        .await
        .unwrap();
    // Opening has no registry side effect; startup publishes explicitly.
    assert!(session.coordination.is_none());
    let prepared =
        crate::local_coordination::prepare_startup(&cli, &paths, Some(dir.as_path())).await;
    assert!(prepared.enabled, "the fixture opts in");
    session.activate_coordination(prepared).await;
    assert_eq!(
        session.workspace.canonicalize().unwrap(),
        first_workspace.canonicalize().unwrap()
    );
    let first_instance = session
        .coordination
        .as_ref()
        .expect("the session registered")
        .instance_id()
        .to_owned();
    let first_row = rows()
        .into_iter()
        .find(|row| row.instance_id == first_instance)
        .expect("the first incarnation is stored");
    assert_eq!(first_row.session_id.as_deref(), Some(first.as_str()));
    assert_eq!(first_row.lifecycle, Lifecycle::Open);

    // A successful saved resume replaces the old incarnation.
    session.resume_saved(&paths, &second).await.unwrap();
    assert_eq!(session.id, second);
    assert_eq!(
        session.workspace.canonicalize().unwrap(),
        second_workspace.canonicalize().unwrap()
    );
    let second_instance = session
        .coordination
        .as_ref()
        .expect("the resumed session registered")
        .instance_id()
        .to_owned();
    assert_ne!(first_instance, second_instance, "a resume is a new incarnation");
    let stored = rows();
    let closed = stored
        .iter()
        .find(|row| row.instance_id == first_instance)
        .expect("the old row is retained");
    assert_eq!(closed.lifecycle, Lifecycle::Closed);
    let fresh = stored
        .iter()
        .find(|row| row.instance_id == second_instance)
        .expect("the fresh row exists");
    assert_eq!(fresh.session_id.as_deref(), Some(second.as_str()));
    assert_eq!(fresh.lifecycle, Lifecycle::Open);
    assert_eq!(
        fresh.workspace.to_path().unwrap().canonicalize().unwrap(),
        second_workspace.canonicalize().unwrap()
    );

    // A failed resume preserves the current guard and its open row.
    assert!(session
        .resume_saved(&paths, &uuid::Uuid::new_v4().to_string())
        .await
        .is_err());
    assert_eq!(
        session.coordination.as_ref().unwrap().instance_id(),
        second_instance
    );
    assert!(rows()
        .iter()
        .any(|row| row.instance_id == second_instance && row.lifecycle == Lifecycle::Open));

    // A changed workspace asks the registry worker to observe it.
    session
        .store
        .db
        .directory_sql(|conn| {
            conn.execute(
                "INSERT INTO deepseek_code_conversation_worktrees (conversation_id, project_id, source_path, repo_path, path, branch) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    session.id,
                    "round06-project",
                    second_workspace.display().to_string(),
                    second_workspace.display().to_string(),
                    third_workspace.display().to_string(),
                    "round06"
                ],
            )
        })
        .unwrap()
        .unwrap();
    let original_cwd = std::env::current_dir().unwrap();
    session.sync_workspace().unwrap();
    std::env::set_current_dir(&original_cwd).unwrap();
    assert_eq!(session.workspace, third_workspace);
    let expected = third_workspace.canonicalize().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let observed = rows()
            .into_iter()
            .find(|row| row.instance_id == second_instance)
            .and_then(|row| row.workspace.to_path().ok())
            .and_then(|path| path.canonicalize().ok());
        if observed.as_deref() == Some(expected.as_path()) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the registry never observed the changed workspace"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // Normal teardown closes the final frontend row.
    session.close_coordination().await;
    assert!(session.coordination.is_none());
    assert!(rows()
        .iter()
        .any(|row| row.instance_id == second_instance && row.lifecycle == Lifecycle::Closed));
}

fn fixture_selection() -> Selection {
    let provider = serde_json::from_value(json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"unused","api_format":"openai","enabled":true,"models":[{"id":"fixture","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]})).unwrap();
    Selection {
        providers: vec![provider],
        provider_id: "fixture".into(),
        model: "fixture".into(),
    }
}

#[tokio::test]
async fn model_context_edit_refreshes_only_the_active_binding() -> Result<()> {
    let root = tempfile::tempdir()?;
    let paths = RuntimePaths::new(root.path().join("data"))?;
    let cli = Cli::try_parse_with_mode_source(["dcl"])?;
    let mut session = Session::open(&cli, &paths, fixture_selection(), None).await?;
    let initial = session.binding_state();
    for (provider, model) in [("other", "fixture"), ("fixture", "other")] {
        session
            .refresh_model_context(provider, model, Some(123))
            .await?;
    }
    assert_eq!(session.binding_state().generation, initial.generation);
    session
        .refresh_model_context("fixture", "fixture", Some(1_050_000))
        .await?;
    assert_eq!(session.context_window().await, Some(1_050_000));
    session
        .refresh_model_context("fixture", "fixture", None)
        .await?;
    assert_eq!(session.context_window().await, None);
    session.close().await
}

/// An opted-in data directory plus the explicit absolute coordination root.
#[cfg(target_os = "linux")]
fn lc_fixture(
    dir: &std::path::Path,
    enabled: bool,
) -> (RuntimePaths, Cli, std::path::PathBuf) {
    use clap::Parser;
    let paths = RuntimePaths::new(dir.join("data")).unwrap();
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    lc_set_enabled(&paths, enabled);
    let root = dir.join("coord");
    let cli = Cli::parse_from(["dcl", "--print", "--coordination-dir", root.to_str().unwrap()]);
    (paths, cli, root)
}

#[cfg(target_os = "linux")]
fn lc_set_enabled(paths: &RuntimePaths, enabled: bool) {
    deepseek_code_core::data_layout::write_config_file(
        paths.layout().config_file("settings.json"),
        format!(r#"{{"localCoordination":{{"enabled":{enabled},"registry":true}}}}"#),
    )
    .unwrap();
}

#[cfg(target_os = "linux")]
fn lc_rows(
    root: &std::path::Path,
) -> Vec<deepseek_code_core::services::local_coordination::Registration> {
    let paths = deepseek_code_core::services::local_coordination::CoordinationPaths {
        root: root.to_path_buf(),
    };
    deepseek_code_core::services::local_coordination::Store::open_read(&paths)
        .unwrap()
        .map(|store| store.rows(100).unwrap())
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn lc_owner_files(root: &std::path::Path) -> usize {
    std::fs::read_dir(root.join("owners"))
        .map(|entries| entries.count())
        .unwrap_or(0)
}

/// Open one saved conversation and publish it, as startup does.
#[cfg(target_os = "linux")]
async fn lc_open(
    cli: &Cli,
    paths: &RuntimePaths,
    id: &str,
    dir: &std::path::Path,
) -> Session {
    let mut session = Session::open(cli, paths, fixture_selection(), Some(id))
        .await
        .unwrap();
    let prepared = crate::local_coordination::prepare_startup(cli, paths, Some(dir)).await;
    assert!(prepared.enabled, "the fixture opts in");
    session.activate_coordination(prepared).await;
    assert!(session.coordination.is_some(), "the fixture registered");
    session
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn resume_rejects_target_replaced_during_end_hook() -> Result<()> {
    resume_during_end_hook(true).await
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn resume_installs_workspace_rebound_during_end_hook() -> Result<()> {
    resume_during_end_hook(false).await
}

#[cfg(target_os = "linux")]
async fn resume_during_end_hook(replace: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (paths, cli, _) = lc_fixture(dir.path(), true);
    let store = SessionStore::new(paths.open_database()?);
    let workspaces = ["first", "selected", "replacement"].map(|name| dir.path().join(name));
    for workspace in &workspaces {
        std::fs::create_dir(workspace)?;
    }
    let first = store.create(&workspaces[0], "fixture", "fixture")?;
    let second = store.create(&workspaces[1], "fixture", "fixture")?;
    let mut session = lc_open(&cli, &paths, &first, dir.path()).await;
    session.lifecycle_owned = true;
    let entered = dir.path().join("hook-entered");
    let release = dir.path().join("hook-release");
    deepseek_code_core::data_layout::write_config_file(paths.layout().config_file("settings.json"), json!({
        "localCoordination":{"enabled":true,"registry":true},
        "hooks":{"SessionEnd":[{"hooks":[{"type":"command","command":format!(
            "touch '{}' && while [ ! -e '{}' ]; do sleep 0.02; done",entered.display(),release.display())}]}]}
    }).to_string())?;
    let change = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !entered.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await?;
        if replace {
            store.db.open_session(&second)?.delete()?;
            store.create_with_id(&workspaces[2], "fixture", "fixture", &second)?;
        } else {
            let other = store.create(&workspaces[2], "fixture", "fixture")?;
            let project = store.db.resume_code(&other)?.1.project_id.unwrap();
            store.db.open_session(&second)?.edit_conversation(&json!({"project_id":project}))?;
        }
        std::fs::write(release, "")?;
        Ok::<_, anyhow::Error>(())
    };
    let (resume, changed) = tokio::join!(session.resume_saved(&paths, &second), change);
    changed?;
    if replace {
        assert!(resume.is_err());
        assert_eq!(session.id, first);
        assert_eq!(session.workspace, workspaces[0]);
        assert!(
            deepseek_code_core::services::session_permission_mode::load(&store.db, &second)?
                .is_none()
        );
    } else {
        resume?;
        assert_eq!(session.id, second);
        assert_eq!(session.workspace, workspaces[2]);
    }
    session.close_coordination().await;
    Ok(())
}

/// A permission write for the target fails before the commit, so the old ID,
/// workspace, provider and guard stay aligned with the still-open row.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn registry_resume_permission_write_failure_preserves_incarnation() {
    use deepseek_code_core::services::local_coordination::Lifecycle;

    let dir = tempfile::tempdir().unwrap();
    let (paths, cli, root) = lc_fixture(dir.path(), true);
    let first_workspace = dir.path().join("first");
    let second_workspace = dir.path().join("second");
    for workspace in [&first_workspace, &second_workspace] {
        std::fs::create_dir_all(workspace).unwrap();
    }
    let store = SessionStore::new(paths.open_database().unwrap());
    let first = store.create(&first_workspace, "fixture", "fixture").unwrap();
    let second = store
        .create(&second_workspace, "fixture", "fixture")
        .unwrap();

    let mut session = lc_open(&cli, &paths, &first, dir.path()).await;
    let guard = session
        .coordination
        .as_ref()
        .unwrap()
        .instance_id()
        .to_owned();
    let waiting = session.waiting_for_continue();
    // The durable mode write is the last fallible step before the commit.
    session
        .store
        .db
        .shard_sql(&second, |conn| {
            conn.execute_batch(&format!(
                "CREATE TRIGGER lc_fixture_permission BEFORE INSERT ON deepseek_code_peripheral_settings \
                     WHEN NEW.key='cli.permission-mode.{second}' \
                     BEGIN SELECT RAISE(ABORT,'fixture permission write'); END;"
            ))
        })
        .unwrap()
        .unwrap();

    let error = session
        .resume_saved(&paths, &second)
        .await
        .expect_err("the fixture write fails");
    assert!(
        format!("{error:#}").contains("fixture permission write"),
        "{error:#}"
    );
    assert_eq!(session.id, first, "the old identity is kept");
    assert_eq!(session.binding_state().provider_id, "fixture");
    assert_eq!(session.binding_state().model, "fixture");
    assert_eq!(
        session.workspace.canonicalize().unwrap(),
        first_workspace.canonicalize().unwrap()
    );
    assert_eq!(
        session.waiting_for_continue(),
        waiting,
        "the waiting state is unchanged"
    );
    assert_eq!(session.coordination.as_ref().unwrap().instance_id(), guard);
    let rows = lc_rows(&root);
    assert!(rows
        .iter()
        .any(|row| row.instance_id == guard && row.lifecycle == Lifecycle::Open));
    assert!(
        !rows
            .iter()
            .any(|row| row.session_id.as_deref() == Some(second.as_str())),
        "no target row was published"
    );

    // Without the fault the same resume commits a fresh incarnation.
    session
        .store
        .db
        .shard_sql(&second, |conn| conn.execute_batch("DROP TRIGGER lc_fixture_permission"))
        .unwrap()
        .unwrap();
    session.resume_saved(&paths, &second).await.unwrap();
    assert_eq!(session.id, second);
    let fresh = session
        .coordination
        .as_ref()
        .expect("the resumed session registered")
        .instance_id()
        .to_owned();
    assert_ne!(fresh, guard);
    let rows = lc_rows(&root);
    assert!(rows
        .iter()
        .any(|row| row.instance_id == guard && row.lifecycle == Lifecycle::Closed));
    assert!(rows
        .iter()
        .any(|row| row.instance_id == fresh && row.lifecycle == Lifecycle::Open));
    session.close_coordination().await;
    assert!(lc_rows(&root)
        .iter()
        .any(|row| row.instance_id == fresh && row.lifecycle == Lifecycle::Closed));
}

/// A target whose hook configuration cannot be read fails the preflight, so
/// the old lifecycle owner, identity and guard are untouched; once the
/// fixture is restored the same transition commits and runs hooks once.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn registry_resume_hook_preflight_failure_preserves_incarnation() {
    use deepseek_code_core::services::local_coordination::Lifecycle;

    let dir = tempfile::tempdir().unwrap();
    let (paths, cli, root) = lc_fixture(dir.path(), true);
    let first_workspace = dir.path().join("first");
    let second_workspace = dir.path().join("second");
    for workspace in [&first_workspace, &second_workspace] {
        std::fs::create_dir_all(workspace).unwrap();
    }
    let marker = dir.path().join("hook-runs");
    deepseek_code_core::data_layout::write_config_file(
        paths.layout().config_file("settings.json"),
        serde_json::json!({
            "localCoordination": {"enabled": true, "registry": true},
            "hooks": {"SessionStart": [{"hooks": [{
                "type": "command",
                "command": format!("printf x >> '{}'", marker.display())
            }]}]}
        })
        .to_string(),
    )
    .unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let first = store.create(&first_workspace, "fixture", "fixture").unwrap();
    let second = store
        .create(&second_workspace, "fixture", "fixture")
        .unwrap();

    let mut session = lc_open(&cli, &paths, &first, dir.path()).await;
    let guard = session
        .coordination
        .as_ref()
        .unwrap()
        .instance_id()
        .to_owned();
    // Stand in for a host that already owns this conversation's lifecycle.
    session.lifecycle_owned = true;

    // A directory where the settings file belongs makes the read fail.
    std::fs::create_dir_all(second_workspace.join(".claude/settings.json")).unwrap();
    let error = session
        .resume_saved(&paths, &second)
        .await
        .expect_err("the preflight read fails");
    assert!(
        format!("{error:#}").contains("settings.json"),
        "{error:#}"
    );
    assert_eq!(session.id, first, "the old identity is kept");
    assert_eq!(
        session.workspace.canonicalize().unwrap(),
        first_workspace.canonicalize().unwrap()
    );
    assert!(session.lifecycle_owned, "the old lifecycle is still owned");
    assert_eq!(session.coordination.as_ref().unwrap().instance_id(), guard);
    assert!(
        !lc_rows(&root)
            .iter()
            .any(|row| row.session_id.as_deref() == Some(second.as_str())),
        "no target row was published"
    );
    assert!(!marker.exists(), "no hook ran before the commit");

    // Restore the fixture: the transition commits and runs hooks exactly once.
    std::fs::remove_dir_all(second_workspace.join(".claude/settings.json")).unwrap();
    session.resume_saved(&paths, &second).await.unwrap();
    assert_eq!(session.id, second);
    assert_eq!(std::fs::read(&marker).unwrap(), b"x", "SessionStart ran once");
    assert!(session.lifecycle_owned);
    let rows = lc_rows(&root);
    assert!(rows
        .iter()
        .any(|row| row.instance_id == guard && row.lifecycle == Lifecycle::Closed));
    assert!(rows.iter().any(|row| {
        row.session_id.as_deref() == Some(second.as_str()) && row.lifecycle == Lifecycle::Open
    }));
    session.close_coordination().await;
}

/// Turning coordination off replaces nothing: a committed resume or clear
/// closes the old row and publishes no new row or owner lease, while the
/// unchanged session keeps its row until the transition.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn registry_settings_off_prevents_resume_and_clear_incarnations() {
    use deepseek_code_core::services::local_coordination::Lifecycle;

    let dir = tempfile::tempdir().unwrap();
    let (paths, cli, root) = lc_fixture(dir.path(), true);
    let mut ids = Vec::new();
    let store = SessionStore::new(paths.open_database().unwrap());
    for name in ["first", "second", "third"] {
        let workspace = dir.path().join(name);
        std::fs::create_dir_all(&workspace).unwrap();
        ids.push(store.create(&workspace, "fixture", "fixture").unwrap());
    }
    let (first, second, third) = (&ids[0], &ids[1], &ids[2]);

    let mut session = lc_open(&cli, &paths, first, dir.path()).await;
    let guard = session
        .coordination
        .as_ref()
        .unwrap()
        .instance_id()
        .to_owned();
    // Disabling settings must not take down the running incarnation.
    lc_set_enabled(&paths, false);
    assert!(lc_rows(&root)
        .iter()
        .any(|row| row.instance_id == guard && row.lifecycle == Lifecycle::Open));
    let owners = lc_owner_files(&root);

    session.resume_saved(&paths, second).await.unwrap();
    assert_eq!(&session.id, second);
    assert!(session.coordination.is_none(), "no incarnation while off");
    let rows = lc_rows(&root);
    assert!(rows
        .iter()
        .any(|row| row.instance_id == guard && row.lifecycle == Lifecycle::Closed));
    assert!(
        !rows
            .iter()
            .any(|row| row.session_id.as_deref() == Some(second.as_str())),
        "no row for the off transition"
    );
    assert_eq!(lc_owner_files(&root), owners, "no new owner lease");

    // The positive control: re-enabling publishes the next transition.
    lc_set_enabled(&paths, true);
    session.resume_saved(&paths, third).await.unwrap();
    assert!(session.coordination.is_some(), "re-enabled transition registers");
    session.close_coordination().await;

    // The clear path behaves the same way on its own fixture.
    let clear_dir = tempfile::tempdir().unwrap();
    let (clear_paths, clear_cli, clear_root) = lc_fixture(clear_dir.path(), true);
    let workspace = clear_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let id = SessionStore::new(clear_paths.open_database().unwrap())
        .create(&workspace, "fixture", "fixture")
        .unwrap();
    let mut cleared = lc_open(&clear_cli, &clear_paths, &id, clear_dir.path()).await;
    let clear_guard = cleared
        .coordination
        .as_ref()
        .unwrap()
        .instance_id()
        .to_owned();
    lc_set_enabled(&clear_paths, false);
    let clear_owners = lc_owner_files(&clear_root);
    let new_id = cleared.clear().await.unwrap();
    assert_ne!(new_id, id);
    assert!(cleared.coordination.is_none(), "no incarnation while off");
    assert_eq!(cleared.id, new_id);
    let rows = lc_rows(&clear_root);
    assert!(rows
        .iter()
        .any(|row| row.instance_id == clear_guard && row.lifecycle == Lifecycle::Closed));
    assert!(
        !rows
            .iter()
            .any(|row| row.session_id.as_deref() == Some(new_id.as_str())),
        "no row for the cleared conversation"
    );
    assert_eq!(lc_owner_files(&clear_root), clear_owners);
}
