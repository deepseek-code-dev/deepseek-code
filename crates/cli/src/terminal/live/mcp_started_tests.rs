use super::*;

#[test]
#[ignore = "interactive ConPTY acceptance"]
fn mcp_completion_terminal_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let keys = temp.path().join("keys.json");
    let paths =
        deepseek_code_core::runtime::RuntimePaths::new(temp.path().to_path_buf()).unwrap();
    let context = crate::services::context(&paths).unwrap();
    context.db.create("child",Default::default()).unwrap();
    context.db.seed_preference("child", deepseek_code_core::db::session_store::settings::CHILD_PROGRESS, &serde_json::json!({"status":"running","started_at":chrono::Utc::now().to_rfc3339(),"output_tokens":125,"output_tokens_estimated":true})).unwrap();
    context
        .db.seed_preference("child", deepseek_code_core::db::session_store::settings::AGENT_DESCRIPTION, &"Streaming fixture")
        .unwrap();
    let mut display = TurnDisplay::new(true, "plan", &keys, vec![]).unwrap();
    display.set_shell_context(temp.path(), "parent");
    display.agent_progress(Some(crate::background_commands::HistoryAddress {session:"child".into(),store:String::new(),incarnation:String::new()}), "child", "general", "started", None);
    let name = "mcp__codegraph__codegraph_explore";
    let input = serde_json::json!({"query":"chat theme composer streaming animation CSS","projectPath":"../fixture","maxFiles":4});
    display.tool_started("mcp-one", name, &input);
    std::thread::sleep(Duration::from_secs(4));
    let output = serde_json::json!([{"type":"text","text":"MCP_BODY_SENTINEL\nSecond body line\nThird body line\nFourth body line\nLAST_BODY_SENTINEL"}]).to_string();
    display.tool_finished("mcp-one", name, &input, &output, false);
    display.tool_finished("mcp-one", name, &input, &output, false);
    context.db.seed_preference("child", deepseek_code_core::db::session_store::settings::CHILD_PROGRESS, &serde_json::json!({"status":"running","started_at":chrono::Utc::now().to_rfc3339(),"output_tokens":1500,"output_tokens_estimated":false})).unwrap();
    display.before_text("MCP_FIXTURE_DONE\n");
    std::thread::sleep(Duration::from_secs(24));
    display.agent_progress(Some(crate::background_commands::HistoryAddress {session:"child".into(),store:String::new(),incarnation:String::new()}), "child", "general", "completed", None);
    display.finish(None);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut input = super::super::input::TerminalInput::new();
        let _ = input.read_prompt("fixture").await;
    });
}

#[test]
fn started_mcp_call_reaches_scrollback_without_expansion_or_frame_clipping() {
    let _presentation = crate::terminal::presentation::scoped(false, true);
    let temp = tempfile::tempdir().unwrap();
    let mut display =
        TurnDisplay::new(false, "ask", &temp.path().join("keys.json"), vec![]).unwrap();
    let (send, receive) = mpsc::channel();
    let (_, actions) = async_mpsc::unbounded_channel();
    display.live = Some(LiveTurn {
        controls: LiveControls { updates: send },
        actions,
        worker: None,
    });
    let name = "mcp__codegraph__codegraph_explore";
    let input = serde_json::json!({"query": "中文🦀".repeat(150), "maxFiles": 12, "projectPath": "../docs"});
    display.tool_started("one", name, &input);
    let header = receive
        .try_iter()
        .find_map(|update| match update {
            Update::ToolStarted(_, header, _) => Some(header),
            _ => None,
        })
        .unwrap();
    assert!(super::super::tool_view::is_mcp_header(&header));
    let mut screen = Frame::default();
    let mut state = State::new("ask".into());
    screen.start_call(&mut state, "one".into(), header, false);
    let rows = screen.scrollback.all();
    assert_eq!(rows.len(), 1);
    let text = super::super::tool_view::plain_terminal_text(&rows[0]);
    assert!(text.contains(name));
    assert!(text.ends_with("(click to expand)"));
    let (rows, _) = running_lines(
        &state,
        30,
        2,
        false,
        2,
        screen.first_running_header_logged(&state),
    );
    assert!(
        rows.is_empty(),
        "pending status belongs inside the compact disclosure"
    );
    let output =
        serde_json::json!([{"type":"text","text":"MCP body\nsecond line"}]).to_string();
    let short = super::super::tool_view::finished(name, &input, &output, false, None, None);
    let full = super::super::tool_view::expanded(name, &input, &output, false, None);
    screen.finish_tool_block("one", short, full);
    let text =
        super::super::tool_view::plain_terminal_text(&screen.scrollback.all().join("\n"));
    assert_eq!(text.matches(name).count(), 1);
    assert!(!text.contains("MCP body"));
    assert!(screen.scrollback.toggle_history(0));
    let text =
        super::super::tool_view::plain_terminal_text(&screen.scrollback.all().join("\n"));
    assert!(text.contains("MCP body"));
    assert!(text.contains("second line"));
    assert!(!text.contains("Exploration:"));
    assert!(!text.contains("\"type\""));
}

#[test]
fn completed_offscreen_call_updates_history_without_replaying_its_title() {
    let mut screen = Frame::default();
    let header = change_view::tool_call("mcp__fixture__inspect({})", "", false);
    let mut pending = header.clone();
    change_view::mark_running(&mut pending);
    let block = screen.log_block(vec![pending.clone()], vec![pending]);
    screen.tool_blocks.insert("offscreen".into(), block);
    for _ in 0..40 {
        screen.log_rendered("later output");
    }
    screen.logs.clear();
    screen.top = Some(12);
    screen.finish_tool_block(
        "offscreen",
        vec![header.clone(), change_view::body("  body")],
        vec![header, change_view::body("  body")],
    );
    assert_eq!(
        screen
            .scrollback
            .all()
            .join("\n")
            .matches("mcp__fixture__inspect")
            .count(),
        1
    );
    assert!(!screen
        .logs
        .iter()
        .any(|(line, _)| line.contains("mcp__fixture__inspect")));
    assert!(screen.scrollback.all().join("\n").contains("body"));
    assert!(!screen.scrollback.all().join("\n").contains('○'));
    assert!(!screen.logged.iter().any(|(_, row)| row.contains('○')));
}

#[test]
fn live_mcp_command_opens_inline_panel_and_yields_to_choice() {
    use crossterm::event::KeyEvent;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = State::new("ask".into());
    let (send, mut receive) = async_mpsc::unbounded_channel();

    // Submitting `/mcp` opens the inline menu and requests a server refresh.
    state.draft.set("/mcp");
    assert!(state.submit(&send).is_none());
    assert!(state.mcp_menu.is_some());
    assert!(state.menu().is_empty());
    assert!(matches!(
        receive.try_recv().unwrap(),
        Action::McpMenu(crate::mcp_menu::McpMenuRequest::Refresh)
    ));

    // Esc closes the menu without cancelling the active turn.
    assert!(state.mcp_menu_key(key(KeyCode::Esc), &send));
    assert!(state.mcp_menu.is_none());
    assert!(receive.try_recv().is_err());

    // Live subcommands submit immediately; others must be re-entered.
    state.draft.set("/mcp disable foo");
    assert!(state.submit(&send).is_none());
    assert!(matches!(
        receive.try_recv().unwrap(),
        Action::Submit(text) if text == "/mcp disable foo"
    ));

    state.draft.set("/mcp remove foo");
    let refusal = state.submit(&send).expect("remove should be refused while working");
    assert!(refusal.contains("/mcp"), "{refusal}");
    assert!(refusal.contains("not queued") && refusal.contains("try again"), "{refusal}");
    assert!(receive.try_recv().is_err());
    assert!(state.queued.is_empty());

    // Choice prompts take precedence over an open `/mcp` panel.
    state.draft.set("/mcp");
    assert!(state.submit(&send).is_none());
    assert!(state.mcp_menu.is_some());
    let (reply, _rx) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice {
        expanded: false,
        preview_offset: 0,
        preview: Vec::new(),
        question: "Proceed?".into(),
        options: vec!["Yes".into(), "No".into()],
        selected: 0,
        amend: None,
        plan_footer: None,
        option_previews: None,
        checked: None,
    });
    assert!(!state.mcp_menu_key(key(KeyCode::Esc), &send));
    assert!(state.mcp_menu.is_some());
}
