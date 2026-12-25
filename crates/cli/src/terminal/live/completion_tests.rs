use super::turn_display::tips_data_dir;
use super::*;
#[test]
fn review_retains_ordered_edits_and_ignores_failed_and_duplicate_results() {
    let temp = tempfile::tempdir().unwrap();
    let mut display = TurnDisplay::new(false, "ask", &temp.path().join("keys.json"), vec![]).unwrap().with_workspace(temp.path());
    let output = |text: &str| serde_json::json!({"success":true,"file_change":{"version":1,"verified":true,"path":"a.rs","added":1,"removed":1,"rows":[{"kind":"removed","old_line":1,"text":"before"},{"kind":"added","new_line":1,"text":text}]}}).to_string();
    display.tool_finished("1", "Edit", &serde_json::json!({}), &output("first"), false);
    display.tool_finished("1", "Edit", &serde_json::json!({}), &output("first"), false);
    display.tool_finished("2", "Edit", &serde_json::json!({}), &output("second"), false);
    display.tool_finished("3", "Edit", &serde_json::json!({}), &output("failed"), true);
    let text = change_view::plain(&display.change_details["a.rs"]);
    assert_eq!(text.matches("first").count(), 1);
    assert!(text.find("first").unwrap() < text.find("second").unwrap());
    assert!(text.contains("before"));
    assert!(!text.contains("failed"));
}

#[test]
fn tips_data_dir_resolves_layout_v2_config_dir_without_nesting_config_twice() {
    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path();
    let layout = deepseek_code_core::data_layout::DataLayout::from_root(data_dir);
    let keybindings = layout.config_file("keybindings.json");
    assert_eq!(tips_data_dir(&keybindings), Some(data_dir));
    // Flat test fixture paths still resolve to their immediate parent.
    let flat = data_dir.join("keys.json");
    assert_eq!(tips_data_dir(&flat), Some(data_dir));

    deepseek_code_core::data_layout::write_config_file(
        layout.config_file("settings.json"),
        r#"{"spinnerTipsEnabled":false}"#,
    )
    .unwrap();
    assert!(
        tips_data_dir(&keybindings)
            .and_then(super::super::tips::next)
            .is_none(),
        "spinnerTipsEnabled:false in layout v2 config/settings.json must disable turn tips"
    );
    assert!(
        !data_dir.join("config").join("config").exists(),
        "tips resolution must never create nested config/config directories"
    );
}

#[test]
fn calls_and_thoughts_name_the_role_whose_turn_it_is() {
    use super::super::tool_view::Role;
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
    let task = serde_json::json!({"goal":"g"});
    let shell = serde_json::json!({"command":"ls"});
    display.checkpoint_role(false);
    display.record_thinking("plan");
    display.tool_started("start", "OperatorStart", &task);
    display.tool_finished("start", "OperatorStart", &task, "go", false);
    display.checkpoint_role(true);
    display.record_thinking("look first");
    display.tool_started("step", "Bash", &shell);
    // A late result keeps the role that made the call.
    display.checkpoint_role(false);
    display.tool_finished("step", "Bash", &shell, "out", false);
    let (mut rows, mut thoughts) = (Vec::new(), Vec::new());
    for update in receive.try_iter() {
        match update {
            Update::Finished(_, _, _, short, _) => rows.push(change_view::plain(&short[..1])),
            Update::Thinking(_, role) => thoughts.push(role),
            _ => {}
        }
    }
    assert_eq!(thoughts, [Some(Role::Supervisor), Some(Role::Operator)]);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows[0].contains("#1 Supervisor OperatorStart"), "{rows:?}");
    assert!(rows[1].contains("#2 Operator "), "{rows:?}");

    let mut state = State::new("ask".into());
    let now = Instant::now();
    state.thinking_span = Some((now, now));
    state.thinking_preview = "look first".into();
    state.thinking_role = Some(Role::Operator);
    assert!(thinking_lines(&state, 80, 2)[0].contains("Operator thinking for 1s"));
}

#[tokio::test]
async fn restore_numbers_counts_every_row_when_legacy_raw_ids_repeat() {
    use clap::Parser;
    use deepseek_code_core::db::message_repo;
    use deepseek_code_core::runtime::{RuntimePaths, SessionStore};
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(root.path().join("data")).unwrap();
    let provider = serde_json::from_value(serde_json::json!({"id":"fixture","name":"Fixture","base_url":"http://127.0.0.1:1","api_key":"fixture-only","api_format":"openai","enabled":true,"models":[{"id":"fixture","name":"Fixture","enabled":true,"supports_vision":false,"supports_web_search":false}]})).unwrap();
    let selection = crate::config::Selection { providers: vec![provider], provider_id: "fixture".into(), model: "fixture".into() };
    let cli = crate::args::Cli::parse_from(["dcl", "--print"]);
    let store = SessionStore::new(paths.open_database().unwrap());
    let id = store.create(root.path(), "fixture", "fixture").unwrap();
    let session = crate::session::Session::open(&cli, &paths, selection, Some(&id)).await.unwrap();
    session.store.db.shard_sql(&session.id, |conn| -> anyhow::Result<()> {
        for (index, message) in ["answer-1", "answer-2"].iter().enumerate() {
            message_repo::insert_message(conn, message, &id, "assistant", "", None, "2026-11-02T00:00:00Z", false, index as i64)?;
            // Old records may repeat the provider raw id across messages.
            message_repo::insert_tool_call(conn, &format!("{message}:same-raw"), message, "Read", Some("{}"), Some("ok"), false, 0)?;
        }
        conn.execute("UPDATE deepseek_code_manifest SET message_count=(SELECT count(*) FROM deepseek_code_messages),content_revision=content_revision+1",[])?;
            Ok(())
    }).unwrap().unwrap();
    let mut display = TurnDisplay::new(
        false,
        "ask",
        &paths.layout().config_file("keybindings.json"),
        vec![],
    )
    .unwrap();
    display.restore_numbers(&session).unwrap();
    assert_eq!(display.numbers.len(), 2);
    assert_eq!(display.numbers.values().copied().max(), Some(2));
    session.close().await.unwrap();
}

#[test]
#[ignore = "requires an interactive terminal"]
fn history_live_terminal_fixture() {
    let mut history = super::super::scrollback::Scrollback::default();
    let prompt = (0..80)
        .map(|i| format!("LIVE_INPUT_{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let rows = history.record_prompt(&prompt);
    for row in rows {
        eprintln!("{row}");
    }
    history.save();
    let temp = tempfile::tempdir().unwrap();
    let live = LiveTurn::start(
        "ask",
        crate::keybindings::load(&temp.path().join("keys.json")).unwrap(),
        vec![],
        None,
    )
    .unwrap();
    live.notice("Live history acceptance");
    std::thread::sleep(Duration::from_secs(12));
    live.finish(None, false);
}

#[test]
#[ignore = "requires an interactive terminal"]
fn file_review_terminal_fixture() {
    let temp = tempfile::tempdir().unwrap();
    let mut display = TurnDisplay::new(true, "ask", &temp.path().join("keys.json"), vec![]).unwrap().with_workspace(temp.path());
    display.notice("File review acceptance fixture");
    for (index, path) in ["src/calc.rs", "notes.txt"].iter().enumerate() {
        let mut rows = vec![serde_json::json!({"kind":"removed","old_line":1,"text":"return 41;"})];
        rows.extend((1..=65).map(|n| serde_json::json!({"kind":"added","new_line":n,"text":format!("return {}; // change {n}", 41 + n)})));
        let output = serde_json::json!({"success":true,"file_change":{"version":1,"verified":true,"path":temp.path().join(path),"added":65,"removed":1,"rows":rows}}).to_string();
        display.tool_finished(&index.to_string(), "Edit", &serde_json::json!({}), &output, false);
    }
    display.finish(None);
    let mut editor = super::super::input::editor::PromptEditor::default();
    editor.set_draft("draft stays editable".into());
    let answer = editor.readline("❯ ").unwrap();
    assert!(matches!(answer, Some(super::super::input::PromptEvent::Line(text)) if text == "draft stays editable"));
    let live = LiveTurn::start("ask", crate::keybindings::load(&temp.path().join("keys.json")).unwrap(), vec![], None).unwrap();
    live.notice("Next turn: previous file changes remain clickable");
    std::thread::sleep(Duration::from_secs(20));
    live.finish(None, false);
}
#[test]
fn changed_files_are_summarised_per_turn() {
    let temp = tempfile::tempdir().unwrap();
    let mut display = TurnDisplay::new(false, "ask", &temp.path().join("keys.json"), vec![]).unwrap().with_workspace(temp.path());
    let output = |path: &str, added: u64, removed: u64| {
        serde_json::json!({"success":true,"file_change":{"path":temp.path().join(path),"added":added,"removed":removed}}).to_string()
    };
    display.tool_finished("1", "Edit", &serde_json::json!({}), &output("src/main.rs", 10, 3), false);
    display.tool_finished("2", "Edit", &serde_json::json!({}), &output("src/main.rs", 2, 0), false);
    display.tool_finished("3", "Write", &serde_json::json!({}), &output("README.md", 4, 0), false);
    display.tool_finished("4", "Write", &serde_json::json!({}), &output("ignored.md", 9, 0), true);
    let lines: Vec<String> = display.change_summary().iter().map(|line| change_view::render(line, usize::MAX, false)).collect();
    assert_eq!(lines[0], "\u{25cf} Changed 2 files (+16 \u{2212}3) \u{b7} Click a file to review · Ctrl+O shows the diffs");
    assert_eq!(lines[1], "    README.md    +4");
    assert_eq!(lines[2], "    src/main.rs  +12 \u{2212}3");
}
#[test]
fn hook_progress_preserves_other_running_hooks_and_underlying_activity() {
    let temp = tempfile::tempdir().unwrap();
    let mut display = TurnDisplay::new(false, "ask", &temp.path().join("keys.json"), vec![]).unwrap();
    display.set_activity("Working: Read");
    display.hook_progress("one", Some("Check A"));
    display.hook_progress("two", Some("Check B"));
    display.hook_progress("one", None);
    assert_eq!(display.hooks.values().collect::<Vec<_>>(), vec!["Check B"]);
    display.hook_progress("two", None);
    assert!(display.hooks.is_empty());
}

#[test]
fn streaming_answer_has_separator_before_its_first_newline() {
    let mut state = State::new("ask".into());
    let mut screen = Frame::default();
    screen.log_block(vec![change_view::body("tool")], vec![change_view::body("tool")]);
    state.block_start = true;
    stream_text(&mut state, &mut screen, "partial");
    assert_eq!(screen.logged.len(), 2);
    assert_eq!(screen.logged[1].1, "");
    stream_text(&mut state, &mut screen, " answer");
    assert_eq!(screen.logged.len(), 2);
    finish_answer(&mut state, &mut screen);
    assert_eq!(screen.logged.len(), 3);
    assert!(screen.logged[2].1.contains("partial answer"));
}

#[test]
fn thought_and_answer_have_exactly_one_separator() {
    let mut state = State::new("ask".into());
    let now = Instant::now();
    state.thinking_span = Some((now, now));
    state.thinking_preview = "reasoning".into();
    let mut screen = Frame::default();
    finish_thought(&mut state, &mut screen);
    state.block_start = true;
    log_answer_line(&mut state, &mut screen, "answer");
    assert_eq!(screen.logged.len(), 3);
    assert_eq!(screen.logged[1].1, "");
    assert!(screen.logged[2].1.contains("answer"));
}

#[test]
fn completed_thinking_is_a_collapsed_block() {
    let mut state = State::new("ask".into());
    let now = Instant::now();
    state.thinking_span = Some((now, now));
    state.thinking_preview = "first\nsecond".into();
    let mut screen = Frame::default();
    finish_thought(&mut state, &mut screen);
    assert!(state.thinking_span.is_none());
    assert!(screen.logged[0]
        .1
        .contains("Thought for 1s 2 lines (click to expand)"));
}

#[test]
fn distinct_results_update_live_details_with_actual_input_without_duplicate_counts() {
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
    let input = serde_json::json!({"file_path":"a.txt"});
    display.tool_started("one", "Read", &input);
    display.tool_finished("one", "Read", &input, "old", false);
    let mut state = State::new("ask".into());
    for update in receive.try_iter() {
        if let Update::Detail(id, title, body) = update {
            state.detail(id, title, body);
        }
    }
    assert_eq!(state.detail_entries.len(), 1);
    display.tool_finished("one", "Read", &input, "old", false);
    assert!(
        receive.try_recv().is_err(),
        "identical mirror must not reset activity or redraw"
    );
    for (name, input, output, failed) in [
        (
            "Read",
            serde_json::json!({"file_path":"a.txt"}),
            "new",
            false,
        ),
        (
            "Read",
            serde_json::json!({"file_path":"b.txt"}),
            "new",
            false,
        ),
        (
            "Read",
            serde_json::json!({"file_path":"b.txt"}),
            "new",
            true,
        ),
        (
            "Other",
            serde_json::json!({"file_path":"b.txt"}),
            "new",
            true,
        ),
    ] {
        display.tool_finished("one", name, &input, output, failed);
        let mut updated = false;
        for update in receive.try_iter() {
            if let Update::Detail(id, title, body) = update {
                assert!(body.contains(&input.to_string()));
                assert!(body.contains(output));
                assert!(title.contains(name));
                assert_eq!(title.contains("error"), failed);
                state.detail(id, title, body);
                updated = true;
            }
        }
        assert!(updated);
        assert_eq!(state.detail_entries.len(), 1);
        assert_eq!(display.finished.len(), 1);
        assert!(display.tools.is_empty());
    }
}
