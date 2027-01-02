use super::*;
#[test]
fn running_compact_shell_retains_every_command_line_before_output() {
    let _settings = crate::terminal::presentation::scoped(false, true);
    let mut state = State::new("ask".into());
    let input = serde_json::json!({"command":"echo first\n# middle\necho last"});
    let mut full =
        crate::terminal::tool_view::compact::expanded_shell_header("Bash", &input, false)
            .unwrap();
    change_view::mark_running(&mut full[0]);
    state.running.push(Running {
        id: "call".into(),
        header: full[0].clone(),
        shell: true,
        execution: Execution::Running(Instant::now()),
    });
    state.shell_commands.insert("call".into(), full);
    let (closed, _) = running_lines(&state, 40, 4, false, 4, false);
    assert_eq!(closed.len(), 1);
    assert!(closed[0].ends_with("(click to expand)"));
    let text = inspected_command(&state, "call").unwrap();
    assert!(text.contains("echo first\n# middle\necho last"), "{text}");
    assert!(inspected_command(&state, "other").is_none());
}

#[test]
fn running_markers_blink_without_moving_the_row_or_its_click_target() {
    let _settings = crate::terminal::presentation::scoped(false, true);
    let mut state = State::new("ask".into());
    state.running.push(Running {
        id: "call".into(),
        header: change_view::running_tool_call("Bash(echo \u{25cb})", Some(1)),
        shell: true,
        execution: Execution::Running(Instant::now()),
    });
    state.shell_commands.insert("call".into(), vec![state.running[0].header.clone()]);
    for color in [false, true] {
        let row = |frame| {
            let (mut rows, hits) = running_lines(&state, 60, 4, color, 4, false);
            assert_eq!(hits.commands, [(0..1, "call".into())]);
            rows.push("     \u{25cb} output".into());
            blink_markers(&mut rows, frame);
            assert_eq!(rows[1], "     \u{25cb} output");
            crate::terminal::markdown::plain_rendered(&rows[0])
        };
        let (on, off) = (row(0), row(BLINK_TICKS));
        assert!(on.starts_with("\u{25cf} #1 Bash(echo \u{25cb})"), "{on}");
        assert!(off.starts_with("  #1 Bash(echo \u{25cb})"), "{off}");
        assert_eq!(on.width(), off.width());
        assert_eq!(on, row(2 * BLINK_TICKS));
        let (_, hits) = running_lines(&state, 60, 4, color, 4, false);
        assert!(!hits.click(&mut state, 1));
        assert!(hits.click(&mut state, 0));
        assert_eq!(state.inspected_shell.take().as_deref(), Some("call"));
    }
}

#[test]
fn compact_pending_read_preserves_disclosure_when_it_finishes() {
    let _settings = super::super::presentation::scoped(false, true);
    let mut state = State::new("ask".into());
    let mut frame = Frame::default();
    let id = "read";
    let header = change_view::tool_call("Read(notes)", "", false);
    state.detail(
        id.into(),
        "Read".into(),
        "Input:\n{\"file_path\":\"notes\"}".into(),
    );
    frame.start_call(
        &mut state,
        id.into(),
        change_view::running_tool_call("Read(notes)", None::<String>),
        false,
    );
    assert!(
        super::super::markdown::plain_rendered(&frame.scrollback.all()[0])
            .starts_with("○ Read(")
    );
    assert_eq!(frame.scrollback.all().len(), 1);
    assert!(running_lines(&state, 80, 8, false, 8, true).0.is_empty());
    assert!(frame.scrollback.click_presentation(0, 80));
    let pending = frame.scrollback.all().join("\n");
    assert!(
        super::super::markdown::plain_rendered(&pending).starts_with("○ Read(")
            && pending.contains("file_path")
            && pending.contains("Running"),
        "{pending}"
    );
    let details = frame.detailed_log(&state, 80, false).join("\n");
    assert_eq!(details.matches("file_path").count(), 1);
    frame
        .finish_call(
            &mut state,
            id,
            "Read",
            false,
            vec![change_view::disclosure_header(
                header.clone(),
                change_view::PREVIEW_HINT,
            )],
            Some(vec![
                header,
                change_view::tool_output("last line", true, false),
            ]),
        )
        .unwrap();
    let result = frame.scrollback.all().join("\n");
    assert!(
        super::super::markdown::plain_rendered(&result).starts_with("● Read(")
            && result.contains("last line")
            && !result.contains("Running"),
        "{result}"
    );
    assert!(frame.scrollback.click_presentation(0, 80));
    assert_eq!(frame.scrollback.all().len(), 1);
}

#[test]
fn compact_interrupted_calls_preserve_final_results_and_mark_missing_results_unknown() {
    use deepseek_code_core::db::message_repo::{ToolCallRow, UNFINISHED_TOOL_RESULT};
    use deepseek_code_core::db::session_store::Stores;

    let _settings = super::super::presentation::scoped(false, true);
    let root = tempfile::tempdir().unwrap();
    let stores = Stores::open(root.path()).unwrap();
    let session = stores.create("interrupted", Default::default()).unwrap();
    let input = serde_json::json!({"file_path":"markers.txt"});
    session
        .write(|history| {
            let message = history.append("assistant", "")?;
            let row = ToolCallRow {
                id: "late".into(),
                message_id: message.clone(),
                name: "Read".into(),
                input: Some(input.to_string()),
                output: Some("saved while draining".into()),
                is_error: false,
                sort_order: 0,
            };
            history.stream_tools(&message, "", &[row], &Default::default())
        })
        .unwrap();
    let mut display =
        TurnDisplay::new(false, "ask", &root.path().join("keys.json"), vec![]).unwrap();
    let (updates, receive) = mpsc::channel();
    let (_, actions) = async_mpsc::unbounded_channel();
    display.live = Some(LiveTurn {
        controls: LiveControls { updates },
        actions,
        worker: None,
    });
    display.set_execution_context(root.path(), session, None);
    for id in ["missing", "late", "done"] {
        display.tool_started(id, "Read", &input);
    }
    display.tool_finished("done", "Read", &input, "already shown", false);
    display.finish_interrupted_calls();
    display.finish_interrupted_calls();
    let results: Vec<_> = receive
        .try_iter()
        .filter_map(|update| match update {
            Update::Finished(id, _, failed, short, Some(full)) => Some((
                id,
                failed,
                change_view::plain(&short),
                change_view::plain(&full),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].0, "done");
    assert!(!results[0].1 && results[0].3.contains("already shown"));
    let (_, failed, short, full) = &results[1];
    assert!(
        *failed && short.contains("Read(markers.txt) · error"),
        "{short}"
    );
    assert!(
        full.contains(UNFINISHED_TOOL_RESULT) && !full.contains("Running"),
        "{full}"
    );
    assert_eq!(results[2].0, "late");
    assert!(!results[2].1 && results[2].3.contains("saved while draining"));
}

#[test]
fn activity_phase_handles_parallel_calls_dialogs_retries_and_cancellation() {
    let mut frame = Frame::default();
    let mut state = State::new("ask".into());
    state.activity = "not a thinking event".into();
    assert!(!state.status_line().contains("thinking"));
    state.set_phase(Phase::Sending);
    assert!(state.status_line().ends_with("· sending)"));
    state.set_phase(Phase::attempt(&serde_json::json!({"outcome":"response_received"})).unwrap());
    assert_eq!(state.phase, Phase::Idle);
    state.set_phase(Phase::attempt(&serde_json::json!({"outcome":"retry_wait"})).unwrap());
    assert!(state.status_line().ends_with("· sending)"));
    state.set_phase(Phase::Thinking);
    assert!(state.status_line().ends_with("· thinking)"));
    stream_text(&mut state, &mut frame, "answer");
    assert_eq!(state.phase, Phase::Idle);
    assert_eq!(state.activity, "Composing");
    for id in ["one", "two"] {
        frame.start_call(&mut state, id.into(), change_view::running_tool_call(id, None::<String>), false);
        assert!(state.status_line().ends_with("· executing)"));
    }
    state.end_call("two");
    assert!(state.status_line().ends_with("· executing)"));
    state.answer = Some(oneshot::channel().0);
    assert!(!state.status_line().contains("executing"));
    state.answer = None;
    assert!(state.status_line().ends_with("· executing)"));
    state.end_call("one");
    assert!(state.status_line().ends_with("· sending)"));
    state.set_phase(Phase::Cancelled);
    state.set_phase(Phase::Sending);
    assert!(!state.status_line().contains("sending"));
}

#[test]
fn compact_pending_calls_finishing_before_paint_keep_earlier_rows() {
    let _settings = super::super::presentation::scoped(false, true);
    let mut frame = Frame::default();
    let mut state = State::new("ask".into());
    frame.log_rendered("earlier reply");
    for id in ["first", "second"] {
        frame.start_call(
            &mut state,
            id.into(),
            change_view::running_tool_call(id, None::<String>),
            false,
        );
    }
    for id in ["first", "second"] {
        frame
            .finish_call(
                &mut state,
                id,
                "Read",
                false,
                vec![change_view::heading(&format!("finished {id}"))],
                None,
            )
            .unwrap();
    }
    let queued: Vec<_> = frame.logs.iter().map(|(text, _)| text.clone()).collect();
    assert_eq!(queued, frame.scrollback.all());
    assert_eq!(
        queued.iter().filter(|row| row.contains("finished")).count(),
        2
    );
}

#[test]
fn compact_active_shell_pager_matches_each_inspected_stream() {
    let _settings = super::super::presentation::scoped(false, true);
    let mut state = State::new("ask".into());
    let root = tempfile::tempdir().unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    state.shell_context = Some((root.path().to_owned(), session.clone()));
    for id in ["alpha", "beta"] {
        let dir = root.path().join("tasks/shell").join(&session).join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("foreground-active"), id).unwrap();
        std::fs::write(
            dir.join("stdout.log"),
            format!("output-{id}\r\nINITIAL_RECORD\rCOMPLETE\nleft\tright\x07"),
        )
        .unwrap();
        let input = serde_json::json!({"command":format!("echo {id}\necho last-{id}")});
        let mut command =
            super::super::tool_view::compact::expanded_shell_header("Bash", &input, false)
                .unwrap();
        change_view::mark_running(&mut command[0]);
        state.shell_commands.insert(id.into(), command);
        state.detail(id.into(), "Bash".into(), format!("Input:\n{input}"));
    }
    let snapshots = ["alpha", "beta"].map(|id| {
        let snapshot = inspected_command(&state, id).unwrap();
        assert!(
            snapshot.contains(&format!("echo last-{id})\n\n[stdout]\noutput-{id}\nINITIAL_RECORDCOMPLETE\nleft    right")),
            "{snapshot}"
        );
        snapshot.trim_end().to_owned()
    });
    let rows = Frame::default().detailed_log(&state, 100, false);
    assert_eq!(rows.join("\n"), snapshots.join("\n\n"));
}

#[test]
fn running_tip_is_visible_with_queue_guidance_as_fallback() {
    let mut state = State::new("ask".into());
    let fallback = state.input_hint();
    state.tip = Some("Use Ctrl+O to inspect this conversation".into());
    assert_eq!(
        state.input_hint(),
        "  \u{23bf}  Tip: Use Ctrl+O to inspect this conversation"
    );
    let (answer, _) = oneshot::channel();
    state.answer = Some(answer);
    assert!(state.input_hint().contains("Answer the question above"));
    state.goal_proposal = Some(("goal".into(), "Proposal".into()));
    assert!(state.input_hint().contains("finish the current question first"));
    state.answer = None;
    assert!(state.input_hint().contains("Ctrl+Y approve"));
    state.goal_proposal = None;
    state.tip = None;
    assert_eq!(state.input_hint(), fallback);
}
fn composer(status: &str) -> Vec<String> {
    ["", status, "hint", "", "rule", "> draft", "rule", "footer"].map(String::from).to_vec()
}
fn place(frame: &mut Frame, terminal: &mut vt100::Parser, content: &[&str], status: &str, cursor: usize) {
    let mut lines: Vec<String> = content.iter().map(|row| row.to_string()).collect();
    lines.extend(composer(status));
    let input_row = lines.len() - 3;
    let (rows, cols) = terminal.screen().size();
    if let Some(output) = frame.place(lines, content.len(), input_row, 2, (cols, rows), &mut || cursor) {
        terminal.process(output.as_bytes());
    }
}
fn screen(terminal: &vt100::Parser) -> Vec<String> {
    terminal.screen().rows(0, 80).collect()
}

#[test]
fn agent_hit_targets_use_visible_rows_after_layout_changes() {
    let rows = vec![
        "padding".into(),
        "● main".into(),
        "  general Child".into(),
        "more agents".into(),
    ];
    assert_eq!(agent_row_at(&rows, 2, 1), Some(0));
    assert_eq!(agent_row_at(&rows, 1, 1), None);
    assert_eq!(agent_row_at(&rows, 3, 3), None);
    assert_eq!(agent_panel_hit(&rows, 1, 1), Some(AgentPanelHit::Main));
    assert_eq!(agent_panel_hit(&rows, 2, 1), Some(AgentPanelHit::Agent(0)));
    assert_eq!(agent_panel_hit(&rows, 3, 3), None);
}

#[test]
#[ignore = "interactive ConPTY acceptance"]
fn session_interaction_terminal_fixture() {
    if std::env::var_os("DCL_FIXTURE_COMPACT").is_some() {
        crate::terminal::presentation::Presentation {
            compact: true,
            e_ink: false,
        }
        .apply();
    }
    let temp = tempfile::tempdir().unwrap();
    let paths =
        deepseek_code_core::runtime::RuntimePaths::new(temp.path().to_path_buf()).unwrap();
    let context = crate::services::context(&paths).unwrap();
    context.db.create("parent", Default::default()).unwrap();
    let child = context.db.create("child", Default::default()).unwrap();
    crate::background_commands::seed_child_read(&child).unwrap();
    context.db.seed_preference("child", deepseek_code_core::db::session_store::settings::CHILD_PROGRESS, &serde_json::json!({"status":"running","preview":"CHILD_DETAIL_SENTINEL","started_at":chrono::Utc::now().to_rfc3339()})).unwrap();
    context
        .db.seed_preference("child", deepseek_code_core::db::session_store::settings::AGENT_DESCRIPTION, &"Child fixture")
        .unwrap();
    let keys = temp.path().join("keys.json");
    let mut display = TurnDisplay::new(true, "ask", &keys, vec![]).unwrap();
    display.set_shell_context(&paths.data_dir, "parent");
    display.agent_progress(Some(context.db.open_session("child").unwrap().address()), "child", "general", "started", None);
    display.before_text(
        &(0..100)
            .map(|index| format!("HISTORY_{index:03} text\n\n"))
            .collect::<String>(),
    );
    display.tool_started("list", "ListDir", &serde_json::json!({"path":"desktop"}));
    display.tool_finished("list", "ListDir", &serde_json::json!({"path":"desktop"}), r#"{"entries":[{"name":"advanced","is_dir":true},{"name":"configuration","is_dir":true}]}"#, false);
    display.tool_started(
        "copy",
        "Bash",
        &serde_json::json!({"command":"echo  COPY_COMMAND_SENTINEL"}),
    );
    display.tool_finished(
        "copy",
        "Bash",
        &serde_json::json!({"command":"echo  COPY_COMMAND_SENTINEL"}),
        r#"{"stdout":"COPY_BODY_SENTINEL\nsecond line"}"#,
        false,
    );
    display.queued_delivered("APPENDED_MESSAGE_SENTINEL");
    display.tool_finished("plan", "ExitPlanMode", &serde_json::json!({}), &serde_json::json!({"approved":true,"planFilePath":"plan.md","message":"Plan approved.","plan":"# PLAN_TITLE_SENTINEL\n\nPLAN_BODY_SENTINEL"}).to_string(), false);
    display.notice("● Message from Agent (child) · queued\n  ⎿  MESSAGE_BODY_SENTINEL");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        loop {
            match display.action().await {
                Some(Action::Submit(text)) if text == "/tasks" => break,
                Some(Action::Submit(text)) if text == "/status" => {
                    display.inspection(&text, "STATUS_SENTINEL")
                }
                Some(Action::Submit(text)) => display.inspection(&text, "INSPECTION_SENTINEL"),
                Some(Action::Cancel) => break,
                _ => {}
            }
        }
    });
    display.set_running_agents(1);
    display.finish(None);
    let mut editor = super::super::input::editor::PromptEditor::default();
    let agent =
        crate::background_commands::foreground_agent(&context, &context.db.open_session("child").unwrap().address(), "general").unwrap();
    editor.set_agent_rows(Box::new(move || (0, vec![agent.clone()])));
    editor.set_subagents(context.clone(), "parent".into());
    editor.set_agent_details(Box::new(move |id| {
        crate::background_commands::agent_execution(&context, id)
    }));
    editor.readline("❯ ").unwrap();
}

#[test]
fn the_activity_line_adds_up_the_tokens_of_the_turn() {
    let mut state = State::new("ask".into());
    assert!(!state.status_line().contains("tokens"));
    state.generated_characters = 40;
    assert!(state.status_line().contains(" \u{b7} \u{2193} 10 tokens"));
    for (request, input, cached, output) in
        [("a", 36_000, 30_000, 20), ("b", 38_000, 36_000, 1_500)]
    {
        state.usage.update(&serde_json::json!({
            "request_id": request, "input_including_cache": input,
            "cache_read": cached, "output": output,
        }));
    }
    state.generated_characters = 0;
    assert!(state.status_line().contains(" \u{b7} \u{2191} 8.0k \u{2193} 1.5k tokens"));
}

#[test]
fn foreground_wait_is_explicit_and_unknown_usage_is_not_zero() {
    let mut state = State::new("ask".into());
    state.foreground_agents.push((crate::background_commands::HistoryAddress {session:"child".into(),store:String::new(),incarnation:String::new()}, "general".into()));
    assert!(state.status_line().contains("Waiting for foreground agent"));
    let agent = crate::background_commands::Agent {
        address: crate::background_commands::HistoryAddress {session: "child".into(), store: String::new(), incarnation: String::new()},
        agent_type: "general".into(),
        description: "Inspect".into(),
        started_ms: 0,
        output_tokens: -1,
        tokens_estimated: false,
    };
    let rows = crate::background_commands::agent_rows(&[agent], 100).join("\n");
    assert!(rows.contains("pending"));
    assert!(!rows.contains("↓ 0 tokens"));
}

#[test]
fn long_completion_matches_the_selection_snapshot_and_reflows() {
    let columns = crate::terminal::size().0;
    let mut terminal = vt100::Parser::new(30, columns, 200);
    let mut frame = Frame::default();
    place(&mut frame, &mut terminal, &[], "working", 0);
    let error = format!("Model API error 400: {}", "service rejects image input ".repeat(6));
    frame.log_rendered(&error);
    place(&mut frame, &mut terminal, &[], "done", 0);
    let bottom = frame.top.unwrap();
    let snapshot = frame.scrollback.screen(bottom, 30);
    let actual: Vec<_> = terminal.screen().rows(0, columns).collect();
    for row in 0..bottom as usize {
        assert_eq!(snapshot[row].trim_end(), actual[row].trim_end());
    }
    frame.scrollback.reflow(240);
    assert!(frame.scrollback.all().iter().any(|line| line == &error));
}

#[test]
fn plan_notice_before_first_turn_keeps_welcome_at_top() {
    let mut terminal = vt100::Parser::new(36, 100, 200);
    terminal.process(b"WELCOME\r\nMODEL\r\nWORKSPACE\r\n\r\n");
    let mut history = super::super::scrollback::Scrollback::default();
    history.set_welcome("WELCOME\nMODEL\nWORKSPACE\n\n".into());
    for row in history.record_prompt("/plan investigate") {
        terminal.process(format!("{row}\r\n").as_bytes());
    }
    for row in history.push_flow("Plan mode enabled. Plan file: fixture.md.", "", "", 99) {
        terminal.process(format!("{row}\r\n").as_bytes());
    }
    let cursor = terminal.screen().cursor_position().0 as usize;
    let mut frame = Frame {
        aligned: history.has_welcome(),
        scrollback: history,
        ..Frame::default()
    };
    place(&mut frame, &mut terminal, &["Thinking"], "working", cursor);
    let rows = screen(&terminal);
    assert_eq!(rows[0], "WELCOME");
    assert_eq!(rows[1], "MODEL");
    assert_eq!(rows[2], "WORKSPACE");
    assert_eq!(rows[35], "footer");
}

#[test]
fn first_turn_keeps_welcome_at_top_and_composer_at_bottom() {
    for height in [24u16, 36, 50] {
        let mut terminal = vt100::Parser::new(height, 100, 200);
        terminal.process(b"WELCOME\r\nMODEL\r\nWORKSPACE\r\n\r\n");
        let mut history = super::super::scrollback::Scrollback::default();
        history.set_welcome("WELCOME\nMODEL\nWORKSPACE\n\n".into());
        for row in history.record_prompt("PROMPT") {
            terminal.process(format!("{row}\r\n").as_bytes());
        }
        let cursor = terminal.screen().cursor_position().0 as usize;
        let mut frame = Frame { aligned: history.has_welcome(), scrollback: history, ..Frame::default() };
        place(&mut frame, &mut terminal, &["Thinking", "Reasoning"], "working", cursor);
        let rows = screen(&terminal);
        assert_eq!(rows[0], "WELCOME");
        assert_eq!(rows[1], "MODEL");
        assert_eq!(rows[2], "WORKSPACE");
        assert_eq!(rows[cursor], "Thinking");
        assert_eq!(rows[height as usize - 1], "footer");
        frame.log_block(vec![change_view::body("Bash(test)")], vec![change_view::body("result")]);
        assert!(frame.scrollback.has_welcome());
    }
}

#[test]
fn live_content_follows_the_transcript_and_the_input_box_never_moves() {
    for height in [16u16, 24, 40] {
        let rows = height as usize;
        let mut terminal = vt100::Parser::new(height, 80, 200);
        terminal.process(b"banner\r\nprompt\r\n");
        let mut frame = Frame::default();
        // The first frame moves the short transcript down onto it.
        place(&mut frame, &mut terminal, &["", "\u{25cf} Thinking for 1s\u{2026}", "  \u{23bf}  reasoning"], "thinking", 2);
        let first = screen(&terminal);
        assert_eq!(first[rows - 1], "footer");
        assert_eq!(first[rows - 3], "> draft");
        assert_eq!(first[rows - 7], "thinking");
        assert_eq!(first[rows - 9], "  \u{23bf}  reasoning");
        assert_eq!(first[rows - 11], "");
        assert_eq!(first[rows - 12], "prompt");
        assert_eq!(terminal.screen().cursor_position(), (height - 3, 2));
        // The reasoning joins the transcript and the call shows in its place.
        frame.log_rendered("Thought for 1s 1 line");
        place(
            &mut frame,
            &mut terminal,
            &["", "○ #1 Bash(ls)", "  \u{23bf}  Running\u{2026}"],
            "working",
            0,
        );
        let second = screen(&terminal);
        assert_eq!(second[rows - 12], "Thought for 1s 1 line");
        assert_eq!(second[rows - 10], "○ #1 Bash(ls)");
        assert_eq!(second[rows - 9], "  \u{23bf}  Running\u{2026}");
        assert_eq!(second[rows - 13], "prompt");
        for row in [rows - 8, rows - 5, rows - 4, rows - 3, rows - 2, rows - 1] {
            assert_eq!(first[row], second[row], "row {row} at height {height}");
        }
        // A shorter frame leaves blank rows above the status line instead
        // of moving anything.
        frame.log_rendered("");
        frame.log_rendered("\u{25cf} #1 Bash(ls)");
        frame.log_rendered("  \u{23bf}  file");
        place(&mut frame, &mut terminal, &[], "working", 0);
        let third = screen(&terminal);
        assert_eq!(third[rows - 9], "  \u{23bf}  file");
        assert_eq!(third[rows - 7], "working");
        assert_eq!(third[rows - 1], "footer");
        // The turn hands over in the idle prompt's layout: completion, a
        // separator row and the prompt's blank row above the same box.
        frame.log_rendered("");
        frame.log_rendered("\u{273b} Worked for 2s");
        frame.input_box = true;
        let (output, row) = frame.hand_off_output(rows, false).unwrap();
        terminal.process(output.as_bytes());
        let done = screen(&terminal);
        assert_eq!(row as usize, rows - 6);
        assert_eq!(done[rows - 7], "\u{273b} Worked for 2s");
        assert_eq!(done[rows - 8], "");
        assert_eq!(done[rows - 9], "  \u{23bf}  file");
        assert_eq!(done[rows - 6], "");
        assert_eq!(done[rows - 5], "");
        for row in rows - 4..rows {
            assert_eq!(done[row], third[row]);
        }
        assert_eq!(terminal.screen().cursor_position(), (height - 6, 0));
    }
}

#[test]
fn hand_off_output_skips_extra_separator_when_scrollback_ends_blank() {
    let rows = 20usize;
    let mut terminal = vt100::Parser::new(rows as u16, 80, 200);
    let mut frame = Frame::default();
    for index in 0..20 {
        let line = format!("row {index}");
        frame.log_rendered(&line);
    }
    place(&mut frame, &mut terminal, &[], "working", 0);
    frame.log_rendered("before interrupt");
    frame.log_rendered("Interrupted");
    frame.log_rendered("");
    frame.input_box = true;
    let (output, row) = frame.hand_off_output(rows, false).unwrap();
    terminal.process(output.as_bytes());
    let done = screen(&terminal);
    // Scrollback already ends with a blank separator, so only the idle
    // composer's single reserved blank row sits above the 4-row input box.
    assert_eq!(row as usize, rows - 5);
    assert_eq!(done[rows - 7], "Interrupted");
    assert_eq!(done[rows - 6], "");
    assert_eq!(done[rows - 5], "");
    assert_eq!(terminal.screen().cursor_position(), (rows as u16 - 5, 0));
}

#[test]
fn a_turn_starting_on_the_bottom_row_keeps_the_rows_above_it() {
    let mut terminal = vt100::Parser::new(20, 80, 200);
    for index in 0..20 {
        terminal.process(format!("row {index}\r\n").as_bytes());
    }
    let mut frame = Frame::default();
    place(&mut frame, &mut terminal, &[], "status", 19);
    let rows = screen(&terminal);
    assert_eq!(rows[10], "row 18");
    assert_eq!(rows[11], "row 19");
    assert_eq!(rows[13], "status");
    assert_eq!(rows[19], "footer");
}

#[test]
fn live_first_frame_takes_over_idle_handoff_without_clear_down_or_box_shift() {
    let mut terminal = vt100::Parser::new(24, 80, 200);
    terminal.process(b"WELCOME\r\nworkspace\r\n\r\n-----\r\n> hello\r\n-----\r\n\r\n");
    // Paint the idle handoff box on the bottom 4 rows (rows 20..24).
    terminal.process(b"\x1b[21;1Hrule\x1b[22;1H> draft\x1b[23;1Hrule\x1b[24;1Hfooter");
    let before = screen(&terminal);
    let mut frame = Frame {
        top: Some(7),
        handed_off: true,
        aligned: true,
        ..Frame::default()
    };
    let mut lines = composer("working");
    let input_row = lines.len() - 3;
    let output = frame
        .place(lines.drain(..).collect(), 0, input_row, 2, (80, 24), &mut || {
            panic!("handoff takeover must not query cursor position")
        })
        .expect("first live frame should render");
    assert!(
        !output.contains("\x1b[J"),
        "handoff takeover with room must not clear-down over the bottom box: {output:?}"
    );
    terminal.process(output.as_bytes());
    let after = screen(&terminal);
    assert_eq!(after[0], "WELCOME");
    assert_eq!(after[4], "> hello");
    assert_eq!(after[17], "working");
    assert_eq!(after[18], "hint");
    for row in 20..24 {
        assert_eq!(after[row], before[row], "bottom box row {row} moved on takeover");
    }
}

#[test]
fn live_first_frame_handoff_on_full_screen_scrolls_without_leaking_old_box() {
    let mut terminal = vt100::Parser::new(14, 80, 200);
    for index in 0..10 {
        terminal.process(format!("transcript {index}\r\n").as_bytes());
    }
    // Bottom 4 rows hold the idle handoff box (rows 10..14).
    terminal.process(b"\x1b[11;1H-----\x1b[12;1H> old\x1b[13;1H-----\x1b[14;1HOLD_FOOTER");
    let mut frame = Frame {
        top: Some(10),
        handed_off: true,
        aligned: true,
        ..Frame::default()
    };
    let lines = composer("working");
    let input_row = lines.len() - 3;
    let output = frame
        .place(lines, 0, input_row, 2, (80, 14), &mut || {
            panic!("handoff takeover must not query cursor position")
        })
        .expect("first live frame should render");
    terminal.process(output.as_bytes());
    let after = screen(&terminal);
    assert_eq!(after[5], "transcript 9");
    assert_eq!(after[7], "working");
    assert_eq!(after[8], "hint");
    assert_eq!(after[13], "footer");
    assert!(
        !after[..6].iter().any(|row| row.contains("OLD_FOOTER")),
        "old handoff footer must not leak into transcript: {after:?}"
    );
}

/// Feeds `output` one byte at a time, as a slow link may deliver it,
/// and checks the exact rows, not just visibility near the bottom.
fn assert_box_never_missing(terminal: &mut vt100::Parser, output: &str) {
    let rows = terminal.screen().size().0 as usize;
    for (index, byte) in output.as_bytes().iter().enumerate() {
        terminal.process(&[*byte]);
        let shown = screen(terminal);
        assert_eq!(
            &shown[rows - 4..],
            ["rule", "> draft", "rule", "footer"],
            "input moved after byte {index} of {output:?}: {shown:?}"
        );
    }
}

#[test]
fn logged_lines_never_blank_the_input_box() {
    let mut terminal = vt100::Parser::new(20, 80, 200);
    let mut frame = Frame::default();
    place(&mut frame, &mut terminal, &["", "live"], "working", 0);
    // A short screen, then one that scrolls the transcript.
    for count in [1, 3, 25] {
        for index in 0..count {
            frame.log_rendered(&format!("line {count}-{index}"));
        }
        let mut lines = vec![String::new(), "live".to_owned()];
        lines.extend(composer("working"));
        let input_row = lines.len() - 3;
        let output = frame.place(lines, 2, input_row, 2, (80, 20), &mut || 0).unwrap();
        assert!(!output.contains("\x1b[J"), "{output:?}");
        assert!(!output.contains("> draft"), "{output:?}");
        assert_box_never_missing(&mut terminal, &output);
    }
    assert!(screen(&terminal).iter().any(|row| row == "line 25-24"));
}

#[test]
fn live_growth_and_wrapped_logs_keep_the_input_fixed_and_reset_margins() {
    let mut terminal = vt100::Parser::new(20, 80, 200);
    let mut frame = Frame::default();
    for index in 0..12 {
        frame.log_rendered(&format!("line {index}"));
    }
    place(&mut frame, &mut terminal, &[], "working", 0);
    for (count, log) in [(2, false), (2, true), (0, false)] {
        if log {
            frame
                .logs
                .push((format!("{}wrapped\r\nlast", "x".repeat(80)), 3));
        }
        let mut lines = vec!["live".to_owned(); count];
        lines.extend(composer("working"));
        let input = lines.len() - 3;
        let output = frame
            .place(lines, count, input, 2, (80, 20), &mut || 0)
            .unwrap();
        assert!(!output.contains("> draft"), "{output:?}");
        assert_box_never_missing(&mut terminal, &output);
    }
    let shown = screen(&terminal);
    assert_eq!(shown[0], "line 5");
    assert_eq!(&shown[8..12], ["wrapped", "last", "", ""]);
    // A subsequent ordinary LF at the bottom scrolls the entire terminal.
    terminal.process(b"\x1b[20;1H\r\n");
    assert_eq!(screen(&terminal)[18], "footer");
}

#[test]
fn a_single_transcript_row_never_scrolls_the_box() {
    let mut terminal = vt100::Parser::new(9, 80, 0);
    let mut frame = Frame::default();
    place(&mut frame, &mut terminal, &[], "working", 0);
    frame.log_rendered("first");
    frame.log_rendered("last");
    let output = frame
        .place(composer("working"), 0, 5, 2, (80, 9), &mut || 0)
        .unwrap();
    assert!(!output.contains("\x1b[1;1r"));
    assert_box_never_missing(&mut terminal, &output);
    assert_eq!(screen(&terminal)[0], "last");
}

#[test]
fn pinned_prompt_restores_the_row_before_queued_logs_scroll_it_out() {
    let mut terminal = vt100::Parser::new(12, 80, 0);
    let mut frame = Frame::default();
    for line in ["original", "second", "third", "fourth"] {
        frame.log_rendered(line);
    }
    place(&mut frame, &mut terminal, &[], "working", 0);
    terminal.process(b"\x1b[1;1Hpinned\x1b[K");
    frame.pinned.height = 1;
    frame.log_rendered("fifth");
    let output = frame
        .place(composer("working"), 0, 5, 2, (80, 12), &mut || 0)
        .unwrap();
    assert!(output.split_once("\r\n").unwrap().0.contains("original"));
    assert_box_never_missing(&mut terminal, &output);
    assert_eq!(
        &screen(&terminal)[..4],
        ["second", "third", "fourth", "fifth"]
    );
}

#[test]
fn hand_off_from_history_restores_the_box_on_the_primary_screen() {
    let mut terminal = vt100::Parser::new(20, 80, 0);
    let mut frame = Frame {
        top: Some(10),
        input_box: true,
        lines: composer("working"),
        ..Frame::default()
    };
    let (output, _) = frame.hand_off_output(20, true).unwrap();
    terminal.process(output.as_bytes());
    assert_eq!(
        &screen(&terminal)[16..],
        ["rule", "> draft", "rule", "footer"]
    );
}

#[test]
fn a_finished_turn_hands_off_without_blanking_the_input_box() {
    let rows = 20usize;
    let mut terminal = vt100::Parser::new(rows as u16, 80, 200);
    let mut frame = Frame::default();
    place(&mut frame, &mut terminal, &["", "streaming reply"], "working", 0);
    frame.log_rendered("\u{25cf} The final reply");
    frame.log_rendered("");
    frame.log_rendered("\u{273b} Worked for 2s");
    frame.input_box = true;
    let (output, _) = frame.hand_off_output(rows, false).unwrap();
    assert!(!output.contains("\x1b[J"), "{output:?}");
    assert!(!output.contains("> draft"), "{output:?}");
    assert_box_never_missing(&mut terminal, &output);
    assert!(screen(&terminal).iter().any(|row| row == "\u{273b} Worked for 2s"));
}

#[test]
fn a_replaced_tool_result_redraws_without_blanking_the_input_box() {
    let mut terminal = vt100::Parser::new(20, 80, 200);
    let mut frame = Frame::default();
    place(&mut frame, &mut terminal, &[], "working", 0);
    let header = change_view::muted("Read(a.rs)");
    let block = frame.log_block(vec![header.clone()], vec![header.clone()]);
    frame.tool_blocks.insert("call".into(), block);
    place(&mut frame, &mut terminal, &[], "working", 0);
    let done = change_view::muted("Read 3 lines");
    frame.finish_tool_block("call", vec![done.clone()], vec![done]);
    let lines = composer("working");
    let input_row = lines.len() - 3;
    let output = frame.place(lines, 0, input_row, 2, (80, 20), &mut || 0).unwrap();
    assert!(!output.contains("\x1b[J"), "{output:?}");
    assert!(!output.contains("> draft"), "{output:?}");
    assert_box_never_missing(&mut terminal, &output);
}

#[test]
fn a_full_screen_takeover_scrolls_without_blanking_the_input_box() {
    let mut terminal = vt100::Parser::new(14, 80, 200);
    for index in 0..10 {
        terminal.process(format!("transcript {index}\r\n").as_bytes());
    }
    // The idle prompt left its box on the bottom rows.
    terminal.process(b"\x1b[11;1Hrule\x1b[12;1H> draft\x1b[13;1Hrule\x1b[14;1Hfooter");
    let mut frame = Frame { top: Some(10), handed_off: true, aligned: true, ..Frame::default() };
    let lines = composer("working");
    let input_row = lines.len() - 3;
    let output = frame
        .place(lines, 0, input_row, 2, (80, 14), &mut || panic!("no cursor query on takeover"))
        .unwrap();
    assert!(!output.contains("\x1b[J"), "{output:?}");
    assert_box_never_missing(&mut terminal, &output);
    let after = screen(&terminal);
    assert_eq!(after[5], "transcript 9");
    assert_eq!(after[13], "footer");
}

#[test]
fn unchanged_frames_write_nothing_and_scrolls_precede_new_rows() {
    let mut terminal = vt100::Parser::new(20, 80, 200);
    let mut frame = Frame::default();
    let lines = || {
        let mut lines = vec![String::new(), "live".to_owned()];
        lines.extend(composer("status"));
        lines
    };
    place(&mut frame, &mut terminal, &["", "live"], "status", 0);
    let input_row = lines().len() - 3;
    assert!(frame.place(lines(), 2, input_row, 2, (80, 20), &mut || 0).is_none());
    // A full screen: each logged line scrolls before any row changes.
    for index in 0..30 {
        frame.log_rendered(&format!("line {index}"));
        let output = frame.place(lines(), 2, input_row, 2, (80, 20), &mut || 0).unwrap();
        if index >= 10 {
            let scroll = output.find("\r\n").unwrap();
            let first_write = output.find("line ").unwrap();
            assert!(scroll < first_write, "the scroll precedes the new rows");
        }
        terminal.process(output.as_bytes());
        let rows = screen(&terminal);
        assert_eq!(rows[19], "footer");
        assert_eq!(rows[17], "> draft");
        assert_eq!(rows[index.min(9)], format!("line {index}"));
    }
}

/// Run in ConPTY to inspect the real renderer, cursor, resize and removal.
#[test]
#[ignore = "interactive ConPTY acceptance"]
fn inspection_terminal_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let paths =
        deepseek_code_core::runtime::RuntimePaths::new(temp.path().to_path_buf()).unwrap();
    let context = crate::services::context(&paths).unwrap();
    context.db.create("child",Default::default()).unwrap();
    context.db.seed_preference("child", deepseek_code_core::db::session_store::settings::CHILD_PROGRESS, &serde_json::json!({"status":"running","preview":"CHILD_EXECUTION_SENTINEL","started_at":chrono::Utc::now().to_rfc3339()})).unwrap();
    context
        .db.seed_preference("child", deepseek_code_core::db::session_store::settings::AGENT_DESCRIPTION, &"Inspect fixture")
        .unwrap();
    let mut display =
        TurnDisplay::new(true, "ask", &temp.path().join("keys.json"), vec![]).unwrap();
    display.set_shell_context(&paths.data_dir, "parent");
    display.agent_progress(Some(crate::background_commands::HistoryAddress {session:"child".into(),store:String::new(),incarnation:String::new()}), "child", "general", "started", None);
    display.tool_started(
        "agent-call",
        "Agent",
        &serde_json::json!({"description":"Inspect fixture"}),
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        loop {
            match display.action().await {
                Some(Action::Submit(command)) if command == "/status" => {
                    display.inspection(&command, "STATUS_SENTINEL\nToken usage: 42")
                }
                Some(Action::Submit(command)) => {
                    display.inspection(&command, "TASKS_SENTINEL\nLatest output")
                }
                Some(Action::Cancel) => break,
                _ => {}
            }
        }
    });
}

#[test]
#[ignore = "interactive ConPTY acceptance"]
fn interruption_terminal_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let mut display = TurnDisplay::new(true, "ask", &temp.path().join("keys.json"), vec![]).unwrap();
    let input = serde_json::json!({"pattern":"sentinel"});
    display.tool_started("grep", "Grep", &input);
    display.tool_finished("grep", "Grep", &input, "No matches found", false);
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        while !matches!(display.action().await, Some(Action::Cancel) | None) {}
    });
    display.finish(Some("Interrupted"));
    std::thread::sleep(Duration::from_secs(2));
}

#[test]
#[ignore = "requires an interactive terminal"]
fn agent_panel_terminal_fixture() {
    let mut state = State::new("default".into());
    state.draft.insert("draft stays editable");
    state.agent_panel = [
        "Grepping mysql-schema.sql and sentinel usage",
        "Locating forward/proxy code",
        "Searching dubbo pages for registries",
    ]
    .iter()
    .enumerate()
    .map(|(i, description)| crate::background_commands::Agent {
        address: crate::background_commands::HistoryAddress {session: format!("fixture-{i}"), store: String::new(), incarnation: String::new()},
        agent_type: "explore".into(),
        description: (*description).into(),
        started_ms: chrono::Utc::now().timestamp_millis() as u64 - [66000, 57000, 52000][i],
        output_tokens: [57800, 91800, 53200][i],
        tokens_estimated: false,
    })
    .collect();
    let mut frame = Frame::default();
    for step in 0..80 {
        if step == 50 { state.agent_panel.clear(); }
        frame.draw(&mut state).unwrap();
        if step < 50 {
            let rows: Vec<_> = frame.lines.iter().map(|line| super::super::tool_view::result_text(line)).collect();
            let main = rows.iter().position(|line| line.contains("● main")).unwrap();
            let draft = rows.iter().position(|line| line.contains("draft stays editable")).unwrap();
            assert!(main < draft);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn draft_rows_show_real_lines_and_scroll_with_the_cursor() {
    let mut draft = InputText::default();
    draft.insert("one\ntwo");
    let (rows, row, column) = input_rows(&draft, "> ", 40);
    assert_eq!(rows, ["> one", "  two"]);
    assert_eq!((row, column), (1, 5));
    assert!(draft.move_row("> ", false));
    assert_eq!(input_rows(&draft, "> ", 40).1, 0);
    assert!(!draft.move_row("> ", false), "the first row leaves Up to history");
    assert!(draft.move_row("> ", true));

    let mut tall = InputText::default();
    tall.insert(&(0..20).map(|i| format!("r{i}")).collect::<Vec<_>>().join("\n"));
    let (rows, row, _) = input_rows(&tall, "> ", 40);
    assert_eq!(rows.len(), MAX_DRAFT_ROWS);
    assert!(rows.last().unwrap().contains("r19"));
    assert_eq!(row, MAX_DRAFT_ROWS - 1);
}

#[test]
fn several_queued_messages_stay_visible_with_a_running_call() {
    let rows = queued_rows(&["first\nline".into(), "second".into(), "third".into()], 60);
    let plain = rows.join("\n");
    assert!(plain.contains("first line") && plain.contains("second") && plain.contains("third"));
    assert_eq!(rows.last().unwrap(), "  \u{23bf}  Queued \u{b7} ctrl+x ctrl+s to send now");
    // Three rows of a running shell call plus the queue fit a 32-row terminal.
    assert!(3 + rows.len() <= content_budget(32));
}

#[test]
fn enter_queues_only_project_aliases_during_a_turn() {
    let root = tempfile::tempdir().unwrap();
    let mut state = State::new("mode".into());
    state.workspace = root.path().join("project");
    std::fs::create_dir(&state.workspace).unwrap();
    state.shell_context = Some((root.path().into(), "session".into()));
    for name in ["a", "拉取"] {
        deepseek_code_core::skills::aliases::save(
            root.path(),
            &state.workspace,
            None,
            name,
            "",
            "prompt",
        )
        .unwrap();
    }
    let (send, mut receive) = async_mpsc::unbounded_channel();
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    for line in ["/a", "/拉取", "/a args && /missing"] {
        state.draft.insert(line);
        let _ = state.menu(); // Each typed draft also renders live completions.
        assert!(state.queue_alias_key(enter, line, &send));
        assert!(matches!(receive.try_recv(), Ok(Action::Queue(text)) if text == line));
    }
    state.draft.insert("/config");
    assert!(!state.queue_alias_key(enter, "/config", &send));
    assert!(state.submit(&send).unwrap().contains("While working"));
    assert!(receive.try_recv().is_err());
}

#[test]
fn vault_commands_never_steer_queue_or_enter_history() {
    let mut state = State::new("mode".into());
    let (send, mut receive) = async_mpsc::unbounded_channel();
    state.draft.insert("/vault add private-value");
    assert!(!state.queue_message(&send));
    state.draft.insert("/vault private-value");
    assert!(!state.submit(&send).unwrap().contains("private-value"));
    assert!(!state.vault_requested);
    assert!(receive.try_recv().is_err());
    assert!(state.history.is_empty());
}

#[test]
fn vault_opens_during_a_turn_and_keeps_a_pending_question() {
    let mut state = State::new("mode".into());
    let (send, mut receive) = async_mpsc::unbounded_channel();
    let (reply, mut answer) = tokio::sync::oneshot::channel();
    state.question(reply);
    state.draft.insert(" /vault ");
    assert!(state.submit(&send).is_none());
    assert!(state.vault_requested);
    assert!(state.answer.is_some() && answer.try_recv().is_err());
    assert!(receive.try_recv().is_err() && state.history.is_empty());
}

#[test]
fn tab_queue_and_enter_steer_use_distinct_actions() {
    let mut state = State::new("mode".into());
    let (send, mut receive) = async_mpsc::unbounded_channel();
    state.draft.insert("later message");
    assert!(state.queue_message(&send));
    assert!(matches!(receive.try_recv().unwrap(), Action::Queue(text) if text == "later message"));
    state.draft.insert("steer now");
    state.submit(&send);
    assert!(matches!(receive.try_recv().unwrap(), Action::Submit(text) if text == "steer now"));
    assert_eq!(state.history, ["later message", "steer now"]);
    assert_eq!(state.history_index, 2);
    assert!(!state.queue_message(&send));
}

#[test]
fn approval_command_expands_and_scrolls_one_row_without_approving() {
    let command = (0..40).map(|i| format!("echo row-{i:02} {}", "x".repeat(90))).collect::<Vec<_>>().join("\n");
    let approval = super::super::tool_view::approval("Bash", &serde_json::json!({"command": command}), None, false);
    let mut choice = Choice { expanded: false, preview_offset: 0, preview: approval.lines, question: approval.question, options: approval.options, selected: 0, amend: None, plan_footer: None, option_previews: None, checked: None };
    assert!(choice.command_preview());
    assert!(change_view::plain(&choice.preview).contains("row-39"));
    let collapsed = choice.preview_rows(40, false);
    assert!(!choice.click_preview(1, 20));
    assert!(!choice.click_preview(18, 20));
    assert!(choice.click_preview(6, 20));
    let expanded = choice.preview_rows(40, false);
    assert!(expanded.len() > collapsed.len());
    assert!(expanded.iter().all(|row| UnicodeWidthStr::width(row.as_str()) <= 40));
    choice.scroll_preview(false, 40, 24);
    assert_eq!(choice.preview_offset, 1);
    choice.scroll_preview(true, 40, 24);
    assert_eq!(choice.preview_offset, 0);
    for _ in 0..200 { choice.scroll_preview(false, 40, 24); }
    let (rows, _, _) = choice_lines(&choice, "", "", "status", "mode", 40, 24);
    assert!(rows.iter().any(|row| row.contains("row-39")));
    assert!(rows.iter().any(|row| row.contains("Yes")));
    assert_eq!(choice.selected, 0);
    assert!(choice.click_preview(6, 20));
    assert!(!choice.expanded);
    assert_eq!(choice.preview_offset, 0);
}

#[test]
fn streamed_markdown_is_independent_of_delta_boundaries() {
    let text = format!(
        "**{}**\r\n- {}\r\n```rust\r\n\tlet text = \"{}\";\r\n\r\n```\r\n",
        "a".repeat(700),
        "word ".repeat(160),
        "中".repeat(240)
    );
    let render = |chunk_size: usize| {
        let mut state = State::new("ask".into());
        state.markdown = super::super::markdown::MarkdownStream::new(true);
        let mut screen = Frame::default();
        let chars: Vec<char> = text.chars().collect();
        for chunk in chars.chunks(chunk_size) {
            let delta: String = chunk.iter().collect();
            stream_text(&mut state, &mut screen, &delta);
            let partial = state.partial.clone();
            let preview = streamed_rows(&state, 40, 2);
            assert!(preview.len() <= 2);
            assert_eq!(state.partial, partial);
        }
        finish_text(&mut state, &mut screen);
        screen
            .logged
            .into_iter()
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
    };
    let whole = render(text.chars().count());
    assert_eq!(render(17), whole);
    assert_eq!(render(1), whole);
    assert!(whole.iter().any(|line| line.contains("\x1b[1m")));
    assert!(!whole.iter().any(|line| line.contains("**")));
}

#[test]
fn detailed_transcript_includes_completed_lines_notices_and_partial_once() {
    let mut state = State::new("ask".into());
    let mut screen = Frame::default();
    stream_text(&mut state, &mut screen, "ANSWER_SENTINEL\n");
    // Notices finish the pending Markdown block before entering scrollback.
    finish_text(&mut state, &mut screen);
    screen.log("NOTICE_SENTINEL").unwrap();
    stream_text(&mut state, &mut screen, "PARTIAL_SENTINEL");
    let logged = screen.detailed_log(&state, 80, false).join("\n");
    for text in ["ANSWER_SENTINEL", "NOTICE_SENTINEL", "PARTIAL_SENTINEL"] {
        assert_eq!(logged.matches(text).count(), 1);
    }
    assert!(logged.find("ANSWER_SENTINEL") < logged.find("NOTICE_SENTINEL"));
    assert!(logged.find("NOTICE_SENTINEL") < logged.find("PARTIAL_SENTINEL"));
}

#[test]
fn detailed_transcript_renders_completed_blocks_once_with_wrapped_diff_colors() {
    let _presentation = crate::terminal::presentation::scoped(false, true);
    use super::super::tool_view;
    let mut state = State::new("ask".into());
    let mut frame = Frame::default();
    let input = serde_json::json!({"file_path":"example"});
    let output = serde_json::json!({"success":true,"file_change":{"verified":true,"version":1,"path":"example","added":1,"removed":1,
        "rows":[{"kind":"removed","old_line":1,"text":"old line"},
                {"kind":"added","new_line":1,"text":"new line LONG_DIFF_TAIL"}]}}).to_string();
    let short = tool_view::finished("Edit", &input, &output, false, None, None);
    let full = tool_view::expanded_block("Edit", &input, &output, false, None, None);
    frame
        .finish_call(&mut state, "edit", "Edit", false, short, Some(full))
        .unwrap();
    state.detail_entries.push((
        "edit".into(),
        "Edit - completed".into(),
        "Input: raw payload".into(),
    ));
    let live = frame.detailed_log(&state, 16, true);
    let idle = super::super::transcript_pager::styled_rows(
        &tool_view::expanded("Edit", &input, &output, false, None),
        16,
        true,
    );
    assert_eq!(live, idle);
    let plain = super::super::markdown::plain_rendered(&live.join("\n"));
    assert_eq!(plain.matches("Updated").count(), 1);
    assert!(!plain.contains("Input:") && !plain.contains("click to"));
    assert!(
        plain
            .split_whitespace()
            .collect::<String>()
            .contains("LONG_DIFF_TAIL"),
        "{plain}"
    );
    assert!(live.last().unwrap().contains("\x1b["));
}

#[test]
fn large_paste_displays_label_but_submits_original_text() {
    let mut draft = InputText::default();
    let text = "中文\n".repeat(100);
    assert!(draft.paste(&text).is_none());
    assert!(input_rows(&draft, "", 80).0[0].starts_with("[Pasted Content 300 chars]"));
    draft.insert(" more");
    assert!(input_rows(&draft, "", 80).0[0].contains("chars] more"));
    assert_eq!(draft.take(), format!("{text} more"));
}

#[test]
fn paste_label_preserves_typed_prefix_and_suffix() {
    let mut draft = InputText::default();
    draft.insert("before after");
    draft.cursor = 7;
    let pasted = "line\n".repeat(100);
    assert!(draft.paste(&pasted).is_none());
    let (rows, _, col) = input_rows(&draft, "", 120);
    let visible = &rows[0];
    assert_eq!(col, visible.len() - "after".len());
    assert!(visible.starts_with("before [Pasted Content"), "{visible}");
    assert!(visible.ends_with("after"), "{visible}");
    let pending = draft.clone().into_pending();
    let chars: Vec<_> = pending.text.chars().collect();
    let (shown, pos) = pending.pastes.display(&chars, pending.cursor.unwrap());
    assert_eq!(&shown.iter().collect::<String>(), visible);
    assert_eq!(pos, col);
    assert_eq!(draft.take(), format!("before {pasted}after"));
}
#[test]
fn multiple_pastes_can_exceed_the_old_live_draft_limit_without_truncation() {
    let mut draft = InputText::default();
    draft.insert("keep ");
    let text = "x".repeat(32_768);
    assert!(draft.paste(&text).is_none());
    draft.insert(" and ");
    assert!(draft.paste(&text).is_none());
    draft.insert(" end");
    let rows = input_rows(&draft, "", 120).0;
    assert_eq!(rows[0].matches("[Pasted Content").count(), 2);
    assert_eq!(draft.take(), format!("keep {text} and {text} end"));
    assert!(draft.paste("first\r\n\n中文").is_none());
    assert_eq!(draft.take(), "first\n\n中文");
}
#[test]
fn permission_cycle_preserves_pending_answer_and_queued_draft() {
    let mut state = State::new("ask".into());
    state.draft.insert("queued draft");
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.draft.insert("unfinished answer");
    let (actions, mut events) = async_mpsc::unbounded_channel();
    state.cycle_permission(&actions);
    assert!(matches!(events.try_recv().unwrap(), Action::CyclePermission));
    assert!(received.try_recv().is_err());
    assert!(state.answer.is_some());
    state.submit(&actions);
    assert_eq!(received.try_recv().unwrap(), "unfinished answer");
    assert_eq!(state.draft.take(), "queued draft");
    assert!(events.try_recv().is_err());
}

#[test]
fn long_thinking_stream_keeps_exact_unicode_prefix_and_all_usage_characters() {
    let mut state = State::new("ask".into());
    state.draft.insert("未提交 draft");
    state.detail(
        "tool-first".into(),
        "Read".into(),
        "unchanged tool output".into(),
    );
    let delta = "中🦀e\u{301}\n0123456789";
    let mut complete = String::new();
    for index in 0..6000 {
        state.append_thinking(delta);
        complete.push_str(delta);
        if index == 2000 {
            state.detail("tool-second".into(), "Bash".into(), "second output".into());
        }
    }
    assert_eq!(state.generated_characters, complete.chars().count());
    assert_eq!(state.thinking_characters, 65536);
    assert_eq!(state.detail_entries.len(), 3);
    assert_eq!(state.detail_entries[0].2, "unchanged tool output");
    assert_eq!(state.detail_entries[2].2, "second output");
    let expected = complete.chars().take(65536).collect::<String>();
    assert_eq!(
        state.detail_entries[state.thinking_entry.unwrap()].2,
        expected
    );
    // A later non-thinking update rebuilds the panel from canonical detail
    // storage, so the prefix must remain exact there too.
    state.detail(
        "tool-first".into(),
        "Read completed".into(),
        "updated output".into(),
    );
    state.details.toggle();
    let panel = state.details.render(100, 12);
    assert!(panel
        .lines
        .iter()
        .any(|(line, _)| line.contains("中🦀e\u{301}")));
    assert_eq!(state.draft.take(), "未提交 draft");
}

#[test]
fn thinking_preview_shows_the_latest_reasoning_as_one_paragraph() {
    let mut state = State::new("ask".into());
    let now = Instant::now();
    state.thinking_span = Some((now, now));
    state.thinking_preview = "The user asked.\n\nLet me   check the files first, then answer.".into();
    let lines = thinking_lines(&state, 30, 3);
    assert_eq!(lines[0], "\u{25cf} Thinking for 1s\u{2026}");
    let rows: Vec<String> = lines[1..].iter().map(|line| line.replace("\x1b[2m", "").replace("\x1b[0m", "")).collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[0].starts_with("  \u{23bf}  "), "{rows:?}");
    assert!(rows[1].starts_with("     ") && rows[1].ends_with("answer."), "{rows:?}");
}

#[test]
fn streamed_thinking_refreshes_open_details_without_resetting_disclosure() {
    let mut state = State::new("ask".into());
    state.append_thinking("first ");
    state.details.toggle();
    assert!(state
        .details
        .render(60, 8)
        .lines
        .iter()
        .any(|(line, _)| line == "first "));
    state.append_thinking("second 中文");
    assert!(state.details.expanded);
    assert!(state
        .details
        .render(60, 8)
        .lines
        .iter()
        .any(|(line, _)| line == "first second 中文"));
    assert_eq!(
        state.generated_characters,
        "first second 中文".chars().count()
    );
    state.details.toggle();
    state.append_thinking(" 🦀");
    state.details.toggle();
    assert!(state
        .details
        .render(60, 8)
        .lines
        .iter()
        .any(|(line, _)| line == "first second 中文 🦀"));
}

#[test]
fn wrapped_rows_preserve_unicode_bytes_and_combining_marks() {
    let text = "ab\u{4e2d}e\u{301}xyz";
    let rows = visual_lines(text, 4);
    assert_eq!(
        rows.iter().map(|(row, _)| row.as_str()).collect::<String>(),
        text
    );
    assert_eq!(rows[0], ("ab\u{4e2d}".into(), 5));
    for (_, end) in rows {
        assert!(text.is_char_boundary(end));
    }
    let words = visual_lines("one two three", 8);
    assert_eq!(words.iter().map(|(row, _)| row.as_str()).collect::<Vec<_>>(), ["one two ", "three"]);
    assert_eq!(words[0].1, 8);
}
#[test]
fn detail_updates_preserve_expansion_and_input_draft() {
    let mut state = State::new("default".into());
    state.draft.insert("unfinished prompt");
    state.detail("tool".into(), "Read".into(), "first".into());
    state.details.toggle();
    state.detail("tool".into(), "Read completed".into(), "second".into());
    assert!(state.details.expanded);
    let panel = state.details.render(60, 8);
    let hit = panel.toggle.unwrap();
    assert!(hit.contains(hit.row, 0));
    assert!(panel.lines.iter().any(|(line, _)| line.contains("second")));
    state.details.toggle();
    assert_eq!(state.draft.take(), "unfinished prompt");
}
#[test]
fn noninteractive_ignores_invalid_keybinding_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("keybindings.json");
    std::fs::write(&path, "not valid JSON").unwrap();
    assert!(TurnDisplay::new(false, "default", &path, vec![]).is_ok());
    assert!(TurnDisplay::new(true, "default", &path, vec![]).is_err());
}

#[test]
fn stable_timer_updates_never_clear_the_frame_or_scroll() {
    let mut terminal = vt100::Parser::new(24, 80, 100);
    let mut frame = Frame::default();
    place(&mut frame, &mut terminal, &["answer"], "working 1s", 0);
    let mut lines = vec!["answer".to_owned()];
    lines.extend(composer("working 2s"));
    let update = frame.place(lines, 1, 6, 2, (80, 24), &mut || 0).unwrap();
    assert!(update.contains("working 2s"));
    assert!(!update.contains("answer"));
    assert!(!update.contains("draft"));
    assert!(!update.contains('\n'));
    assert!(!update.contains("\x1b[J"));
}
#[test]
fn node_ui_only_the_node_tool_gets_command_controls() {
    let mut state = State::new("ask".into());
    let mut frame = Frame::default();
    state.detail("one".into(), "Node".into(), "console.log(42)".into());
    frame.start_call(&mut state, "one".into(), change_view::running_tool_call("Node", None::<String>), true);
    state.activity = "Working".into();
    assert!(state.running_command());
    assert!(!state.status_line().contains("console.log"));
    state.end_call("one");
    assert!(!state.running_command());
    state.detail("two".into(), "NodeInfo".into(), "query".into());
    frame.start_call(&mut state, "two".into(), change_view::running_tool_call("Node", None::<String>), false);
    assert!(!state.running_command());
}

#[test]
fn bash_activity_keeps_command_out_of_working_status() {
    let mut state = State::new("ask".into());
    state.activity = "Running Bash(echo fixture)".into();
    let status = state.status_line();
    assert!(status.contains("Working"));
    assert!(!status.contains("echo fixture"));
}
#[test]
fn questions_preserve_drafts_and_do_not_queue_answers() {
    let mut state = State::new("ask".into());
    state.draft.insert("queued draft");
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.draft.insert("yes");
    let (actions, mut events) = async_mpsc::unbounded_channel();
    state.submit(&actions);
    assert_eq!(received.try_recv().unwrap(), "yes");
    assert_eq!(state.draft.take(), "queued draft");
    assert!(events.try_recv().is_err());
}
#[test]
fn tab_adds_a_note_to_yes_or_no() {
    use crossterm::event::KeyEvent;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = State::new("ask".into());
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Proceed?".into(), options: vec!["Yes".into(), "Always".into(), "No".into()], selected: 1, amend: None, plan_footer: None, option_previews: None, checked: None });
    // The remember choice takes no note.
    assert!(state.choice_key(key(KeyCode::Tab)));
    assert!(state.choice.as_ref().unwrap().amend.is_none());
    assert!(state.choice_key(key(KeyCode::Up)));
    assert!(state.choice_key(key(KeyCode::Tab)));
    assert_eq!(state.choice.as_ref().unwrap().label(0), "Yes, and tell DeepSeek Code what to do next");
    for ch in "use -5 instead".chars() {
        assert!(state.choice_key(key(KeyCode::Char(ch))));
    }
    assert_eq!(state.choice.as_ref().unwrap().label(0), "Yes, use -5 instead");
    let (_, _, column) = choice_lines(state.choice.as_ref().unwrap(), &state.kept, &state.typeahead, "status", "esc", 80, 24);
    assert_eq!(column, " \u{276f} 1. Yes, use -5 instead".chars().count());
    // Esc leaves the note without interrupting.
    assert!(state.choice_key(key(KeyCode::Esc)));
    assert!(state.choice.as_ref().unwrap().amend.is_none());
    assert!(state.choice_key(key(KeyCode::Up)));
    assert!(state.choice_key(key(KeyCode::Tab)));
    assert_eq!(state.choice.as_ref().unwrap().label(2), "No, and tell DeepSeek Code what to do differently");
    for ch in "keep it".chars() {
        state.choice_key(key(KeyCode::Char(ch)));
    }
    assert!(state.choice_key(key(KeyCode::Enter)));
    assert_eq!(received.try_recv().unwrap(), "3\nkeep it");
}
#[test]
fn menu_questions_answer_with_arrows_numbers_and_esc_as_no() {
    use crossterm::event::KeyEvent;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = State::new("ask".into());
    state.draft.insert("queued draft");
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Proceed?".into(), options: vec!["Yes".into(), "Always".into(), "No".into()], selected: 0, amend: None, plan_footer: None, option_previews: None, checked: None });
    assert!(state.choice_key(key(KeyCode::Up)));
    assert_eq!(state.choice.as_ref().unwrap().selected, 2);
    assert!(state.choice_key(key(KeyCode::Down)));
    assert!(state.choice_key(key(KeyCode::Down)));
    // An unrelated key does not answer; printable keys would be typeahead.
    assert!(state.choice_key(key(KeyCode::F(1))));
    assert!(state.choice_key(key(KeyCode::Enter)));
    assert_eq!(received.try_recv().unwrap(), "2");
    assert!(state.choice.is_none() && state.answer.is_none());
    assert_eq!(state.draft.take(), "queued draft");

    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Proceed?".into(), options: vec!["Yes".into(), "No".into()], selected: 0, amend: None, plan_footer: None, option_previews: None, checked: None });
    assert!(state.choice_key(key(KeyCode::Char('3'))));
    assert!(received.try_recv().is_err());
    assert!(state.choice_key(key(KeyCode::Char('2'))));
    assert_eq!(received.try_recv().unwrap(), "2");
    // Esc answers the last choice, No.
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Proceed?".into(), options: vec!["Yes".into(), "Always".into(), "No".into()], selected: 0, amend: None, plan_footer: None, option_previews: None, checked: None });
    assert!(state.choice_key(key(KeyCode::Esc)));
    assert_eq!(received.try_recv().unwrap(), "3");
    // A question shows the focused option's preview and takes typed text last.
    let previews = vec![vec![change_view::body("tabs preview")], vec![change_view::body("spaces preview")], Vec::new()];
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Indent?".into(), options: vec!["Tabs".into(), "Spaces".into(), "Type something else".into()], selected: 0, amend: None, plan_footer: None, option_previews: Some(previews), checked: None });
    let shown = |state: &State| choice_lines(state.choice.as_ref().unwrap(), &state.kept, &state.typeahead, "status", "esc to interrupt", 60, 24).0.join("\n");
    assert!(shown(&state).contains("tabs preview") && !shown(&state).contains("spaces preview"));
    assert!(state.choice_key(key(KeyCode::Down)));
    assert!(shown(&state).contains("spaces preview") && !shown(&state).contains("tabs preview"));
    assert!(state.choice_key(key(KeyCode::Down)));
    assert!(shown(&state).contains("tab to type"));
    for ch in "own".chars() { assert!(state.choice_key(key(KeyCode::Char(ch)))); }
    assert!(state.choice_key(key(KeyCode::Enter)));
    assert_eq!(received.try_recv().unwrap(), "3\nown");
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Indent?".into(), options: vec!["Tabs".into(), "Type something else".into()], selected: 0, amend: None, plan_footer: None, option_previews: Some(vec![Vec::new(), Vec::new()]), checked: None });
    assert!(state.choice_key(key(KeyCode::Esc)));
    assert_eq!(received.try_recv().unwrap(), "esc");
    // multiSelect: space and numbers toggle, enter submits the checked set.
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Features?".into(), options: vec!["A".into(), "B".into(), "C".into(), "Type something else".into()], selected: 0, amend: None, plan_footer: None, option_previews: Some(vec![Vec::new(); 4]), checked: Some(vec![false; 4]) });
    assert!(state.choice_key(key(KeyCode::Char(' '))));
    assert!(state.choice_key(key(KeyCode::Char('3'))));
    assert!(shown(&state).contains("[x] A") && shown(&state).contains("[ ] B") && shown(&state).contains("[x] C"));
    assert!(shown(&state).contains("space to toggle"));
    assert!(received.try_recv().is_err());
    assert!(state.choice_key(key(KeyCode::Enter)));
    assert_eq!(received.try_recv().unwrap(), "m:1,3");
    let (rows, selected, _) = choice_lines(&Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Proceed?".into(), options: vec!["Yes".into(), "No".into()], selected: 1, amend: None, plan_footer: None, option_previews: None, checked: None }, "", "", "status", "esc to interrupt", 40, 24);
    assert_eq!(rows.len() - selected, 5);
    // The approval preview sits between the rule and the question and is
    // clipped to the screen; answering removes the whole box.
    let preview = (0..30).map(|row| change_view::body(&format!("line {row}"))).collect();
    let choice = Choice { expanded: false, preview_offset: 0, preview, question: "Proceed?".into(), options: vec!["Yes".into(), "No".into()], selected: 0, amend: None, plan_footer: None, option_previews: None, checked: None };
    let (rows, _, _) = choice_lines(&choice, "", "", "status", "esc to interrupt", 40, 20);
    let strip = |row: &String| {
        let mut text = String::new();
        let mut escape = false;
        for ch in row.chars() {
            match (escape, ch) {
                (_, '\x1b') => escape = true,
                (true, 'm') => escape = false,
                (true, _) => {}
                (false, ch) => text.push(ch),
            }
        }
        text
    };
    let plain: Vec<String> = rows.iter().map(strip).collect();
    assert_eq!(rows.len(), 19);
    assert_eq!(plain[3], "line 0");
    assert!(plain.iter().any(|row| row.contains("more lines")), "{plain:?}");
    assert!(plain.iter().position(|row| row.contains("Proceed?")) > plain.iter().position(|row| row.contains("more lines")));
}
#[test]
fn free_answer_number_starts_editing_and_question_marks_are_text() {
    use crossterm::event::KeyEvent;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for multi in [false, true] {
        let mut state = State::new("ask".into());
        let (reply, mut received) = oneshot::channel();
        state.question(reply);
        state.choice = Some(Choice {
            expanded: false,
            preview_offset: 0,
            preview: Vec::new(),
            question: "Which robot?".into(),
            options: vec!["A".into(), "B".into(), "Type something else".into()],
            selected: 0,
            amend: None,
            plan_footer: None,
            option_previews: Some(vec![Vec::new(); 3]),
            checked: multi.then(|| vec![true, false, false]),
        });
        assert!(state.choice_key(key(KeyCode::Char('3'))));
        assert!(state.choice.as_ref().unwrap().free_answer());
        assert!(state.choice_key(key(KeyCode::Enter)));
        assert!(received.try_recv().is_err());
        assert!(state.choice_key(key(KeyCode::Char('?'))));
        assert!(state.choice.as_mut().unwrap().paste_answer("中文\r\n2?\r3"));
        assert!(state.choice_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::SHIFT)));
        assert!(received.try_recv().is_err());
        assert!(state.choice_key(key(KeyCode::Enter)));
        let prefix = if multi { "m:1" } else { "3" };
        assert_eq!(received.try_recv().unwrap(), format!("{prefix}\n?中文\n2?\n3?"));
    }
}

#[test]
fn question_menu_wraps_the_prompt_choices_and_pasted_answer() {
    let mut choice = Choice {
        expanded: false,
        preview_offset: 0,
        preview: Vec::new(),
        question: "Which documentation should we publish?".into(),
        options: vec![
            "Publish all the documentation".into(),
            "Type something else".into(),
        ],
        selected: 0,
        amend: None,
        plan_footer: None,
        option_previews: Some(vec![Vec::new(); 2]),
        checked: None,
    };
    assert!(!choice.paste_answer("do not submit"));
    choice.selected = 1;
    assert!(choice.paste_answer("只发布英文版\n"));
    assert!(choice.paste_answer("keep the draft"));
    let (rows, selected, column) = choice_lines(&choice, "", "", "status", "mode", 21, 24);
    let plain = |line: &String| crate::terminal::tool_view::plain_terminal_text(line);
    let text = rows.iter().map(plain).collect::<String>();
    assert!(text.contains(&choice.question), "{text}");
    assert!(text.contains(&choice.options[0]), "{text}");
    assert!(text.contains("只发布英文版"), "{text}");
    assert_eq!(plain(&rows[rows.len() - selected]), "keep the draft");
    assert_eq!(column, "keep the draft".len());
    let (small, selected, _) = choice_lines(&choice, "", "", "status", "mode", 21, 8);
    assert_eq!(plain(&small[small.len() - selected]), "keep the draft");
    assert!(small.len() < 8);
}

#[test]
fn typing_during_a_permission_prompt_does_not_answer_it() {
    use crossterm::event::KeyEvent;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = State::new("ask".into());
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Do you want to proceed?".into(), options: vec!["Yes".into(), "Yes, and don't ask again".into(), "No".into()], selected: 0, amend: None, plan_footer: None, option_previews: None, checked: None });
    let typed = "/mcp state mockweather user-only";
    for ch in typed.chars() {
        assert!(state.choice_key(key(KeyCode::Char(ch))));
    }
    // The k in "mockweather" no longer moves the selection, and Enter
    // does not answer while text is buffered.
    assert!(received.try_recv().is_err());
    assert!(state.choice.is_some());
    assert!(state.choice_key(key(KeyCode::Enter)));
    assert!(received.try_recv().is_err());
    assert!(state.choice.is_some());
    assert_eq!(state.typeahead, typed);
    assert_eq!(state.choice.as_ref().unwrap().selected, 0);
    let shown = choice_lines(state.choice.as_ref().unwrap(), &state.kept, &state.typeahead, "status", "esc to interrupt", 100, 24).0.join("\n");
    assert!(shown.contains("Typed ahead: /mcp state mockweather user-only"), "{shown}");
    assert!(shown.contains("Esc keeps it and returns to the choices"), "{shown}");
}
#[test]
fn esc_keeps_typed_text_and_lets_the_prompt_be_answered() {
    use crossterm::event::KeyEvent;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = State::new("ask".into());
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Proceed?".into(), options: vec!["Yes".into(), "Always".into(), "No".into()], selected: 0, amend: None, plan_footer: None, option_previews: None, checked: None });
    for ch in "next task".chars() {
        assert!(state.choice_key(key(KeyCode::Char(ch))));
    }
    // Esc moves the buffer aside instead of answering or deleting it.
    assert!(state.choice_key(key(KeyCode::Esc)));
    assert!(received.try_recv().is_err());
    assert!(state.choice.is_some());
    assert!(state.typeahead.is_empty());
    assert_eq!(state.kept, "next task");
    let shown = choice_lines(state.choice.as_ref().unwrap(), &state.kept, &state.typeahead, "status", "esc to interrupt", 80, 24).0.join("\n");
    assert!(shown.contains("Kept for the input: next task"), "{shown}");
    assert!(shown.contains("answer the prompt as usual"), "{shown}");
    // The choices answer as usual again and the kept text returns.
    assert!(state.choice_key(key(KeyCode::Char('2'))));
    assert_eq!(received.try_recv().unwrap(), "2");
    assert!(state.choice.is_none());
    assert_eq!(state.draft.take(), "next task");
    assert!(state.kept.is_empty());
}
#[test]
fn esc_twice_keeps_both_parts() {
    use crossterm::event::KeyEvent;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = State::new("ask".into());
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Proceed?".into(), options: vec!["Yes".into(), "Always".into(), "No".into()], selected: 0, amend: None, plan_footer: None, option_previews: None, checked: None });
    for ch in "ab".chars() {
        assert!(state.choice_key(key(KeyCode::Char(ch))));
    }
    assert!(state.choice_key(key(KeyCode::Esc)));
    for ch in "cd".chars() {
        assert!(state.choice_key(key(KeyCode::Char(ch))));
    }
    assert!(state.choice_key(key(KeyCode::Esc)));
    assert_eq!(state.kept, "abcd");
    assert!(state.typeahead.is_empty());
    assert!(received.try_recv().is_err());
    assert!(state.choice_key(key(KeyCode::Enter)));
    assert_eq!(received.try_recv().unwrap(), "1");
    assert_eq!(state.draft.take(), "abcd");
    assert!(state.kept.is_empty());
}
#[test]
fn typeahead_returns_to_the_input_after_the_prompt_is_answered() {
    use crossterm::event::KeyEvent;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let plain = || Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Proceed?".into(), options: vec!["Yes".into(), "Always".into(), "No".into()], selected: 0, amend: None, plan_footer: None, option_previews: None, checked: None };
    let mut state = State::new("ask".into());
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(plain());
    // Backspace empties the buffer, which returns the digits to answers.
    for ch in "hello".chars() {
        assert!(state.choice_key(key(KeyCode::Char(ch))));
    }
    for _ in 0..5 {
        assert!(state.choice_key(key(KeyCode::Backspace)));
    }
    assert!(state.typeahead.is_empty());
    assert!(state.choice_key(key(KeyCode::Char('1'))));
    assert_eq!(received.try_recv().unwrap(), "1");
    assert!(state.choice.is_none());

    // A prompt closed by the caller keeps the typed text, appended to
    // the draft it hid.
    let mut state = State::new("ask".into());
    state.draft.insert("queued ");
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(plain());
    for ch in "hello".chars() {
        assert!(state.choice_key(key(KeyCode::Char(ch))));
    }
    state.answer_choice();
    assert_eq!(received.try_recv().unwrap(), "1");
    assert_eq!(state.draft.take(), "queued hello");
    assert!(state.typeahead.is_empty());
}
#[test]
fn digits_and_shortcuts_still_answer_with_an_empty_typeahead() {
    use crossterm::event::KeyEvent;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = State::new("ask".into());
    let (reply, mut received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Proceed?".into(), options: vec!["Yes".into(), "Always".into(), "No".into()], selected: 0, amend: None, plan_footer: None, option_previews: None, checked: None });
    assert!(state.choice_key(key(KeyCode::Char('2'))));
    assert_eq!(received.try_recv().unwrap(), "2");
    assert!(state.choice.is_none() && state.typeahead.is_empty());
}
#[test]
fn j_and_k_do_not_move_a_permission_selection() {
    use crossterm::event::KeyEvent;
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let mut state = State::new("ask".into());
    let (reply, _received) = oneshot::channel();
    state.question(reply);
    state.choice = Some(Choice { expanded: false, preview_offset: 0, preview: Vec::new(), question: "Proceed?".into(), options: vec!["Yes".into(), "Always".into(), "No".into()], selected: 1, amend: None, plan_footer: None, option_previews: None, checked: None });
    assert!(state.choice_key(key(KeyCode::Char('j'))));
    assert!(state.choice_key(key(KeyCode::Char('k'))));
    assert_eq!(state.choice.as_ref().unwrap().selected, 1);
    assert_eq!(state.typeahead, "jk");
}
#[test]
fn cancelled_question_discards_answer_and_restores_original_draft() {
    let mut state = State::new("ask".into());
    state.draft.insert("original draft");
    let (reply, receive) = oneshot::channel();
    state.question(reply);
    state.draft.insert("late yes");
    drop(receive);
    assert!(state.dismiss_closed_question());
    assert_eq!(state.draft.take(), "original draft");
    assert!(state.answer.is_none());
    assert!(!state.dismiss_closed_question());
    let (reply, mut receive) = oneshot::channel();
    state.question(reply);
    state.draft.insert("fresh no");
    state.submit(&async_mpsc::unbounded_channel().0);
    assert_eq!(receive.try_recv().unwrap(), "fresh no");
}
#[test]
fn side_questions_and_queued_prompts_are_distinct() {
    let mut state = State::new("ask".into());
    let (send, mut receive) = async_mpsc::unbounded_channel();
    state.draft.insert("/btw question");
    state.submit(&send);
    assert!(matches!(
        receive.try_recv().unwrap(),
        Action::SideQuestion(_)
    ));
    state.draft.insert("next task");
    state.submit(&send);
    assert!(matches!(receive.try_recv().unwrap(), Action::Submit(_)));
    // Text that waits for the turn to end is not printed back.
    for waits in ["# use pnpm", "!ls", "# Heading\nbody"] {
        state.draft.insert(waits);
        assert!(state.submit(&send).is_none(), "{waits}");
        assert!(matches!(receive.try_recv().unwrap(), Action::Submit(text) if text == waits));
    }
    state.draft.insert("/permissions bypass");
    state.submit(&send);
    assert!(receive.try_recv().is_err());
}
#[test]
fn status_answers_during_a_turn_while_other_commands_wait() {
    let mut state = State::new("ask".into());
    let (send, mut receive) = async_mpsc::unbounded_channel();
    for prompt in ["/status", "/status --check", "/tasks", "/tasks show example"] {
        state.draft.insert(prompt);
        assert!(state.submit(&send).is_none());
        assert!(matches!(receive.try_recv().unwrap(), Action::Submit(text) if text == prompt));
    }
    state.draft.insert("/cost");
    assert!(state.submit(&send).is_some());
    assert!(receive.try_recv().is_err());
}

#[test]
fn live_goal_controls_reach_owner_without_accepting_other_slash_commands() {
    let mut state = State::new("ask".into());
    let (send, mut receive) = async_mpsc::unbounded_channel();
    for prompt in ["/goal", "/goal clear", "/goal STOP", "/goal off"] {
        state.draft.insert(prompt);
        assert!(state.submit(&send).is_none());
        assert!(matches!(receive.try_recv().unwrap(), Action::Submit(text) if text == prompt));
    }
    state.draft.insert("/goal start a different task");
    assert!(state.submit(&send).is_some());
    assert!(receive.try_recv().is_err());
}

#[test]
fn goal_decision_is_separate_from_prompts_and_preserves_the_draft() {
    let mut state = State::new("ask".into());
    let (send, mut receive) = async_mpsc::unbounded_channel();
    state.draft.insert("my unfinished next prompt");
    state.goal_proposal = Some(("proposal-id".into(), "Run tests".into()));
    state.decide_goal(true, &send);
    assert!(matches!(receive.try_recv().unwrap(), Action::GoalDecision { id, approved: true } if id == "proposal-id"));
    assert_eq!(state.draft.take(), "my unfinished next prompt");
    state.decide_goal(false, &send);
    assert!(receive.try_recv().is_err());
}

#[test]
fn slash_menu_lists_only_commands_that_run_during_a_turn() {
    let mut state = State::new("ask".into());
    state.draft.set("/");
    let names: Vec<_> = state.menu().into_iter().map(|(name, _)| name).collect();
    assert_eq!(
        names,
        vec![
            "/agents",
            "/background",
            "/btw",
            "/copy-session-id",
            "/goal",
            "/mcp",
            "/status",
            "/subagents",
            "/tasks",
            "/vault",
            "/voice"
        ]
    );
    state.draft.set("/bt");
    assert!(state.menu_key(crossterm::event::KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)));
    assert_eq!(state.draft.chars.iter().collect::<String>(), "/btw ");
    assert!(state.menu().is_empty());
    state.draft.set("/zz");
    assert!(state.menu().is_empty());
}

#[test]
fn unanswered_goal_does_not_block_commands_after_the_model_finishes() {
    let mut state = State::new("ask".into());
    let (send, mut receive) = async_mpsc::unbounded_channel();
    state.goal_proposal = Some(("proposal-id".into(), "Run tests".into()));
    state.draft.insert("/model");
    state.submit(&send);
    assert!(receive.try_recv().is_err());
    state.activity = "Task complete · goal proposal awaiting your choice".into();
    state.draft.insert("/model");
    state.submit(&send);
    assert!(matches!(receive.try_recv().unwrap(), Action::Submit(command) if command == "/model"));
}
