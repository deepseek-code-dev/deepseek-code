#[test]
fn repaint_main_viewport_restores_upper_rows_and_invalidates_screen() {
    let mut above = crate::terminal::scrollback::Scrollback::default();
    for i in 0..20 {
        above.push(format!("HISTORY_LINE_{i:02}"), None);
    }
    let mut screen = Screen::pinned();
    screen.top = Some(15);
    screen.transcript_end = Some(15);
    screen.invalidated = false;

    let mut out = Vec::new();
    let repainted = repaint_main_viewport_to(&mut out, &above, &mut screen, 5, 80, 20).unwrap();
    assert!(repainted);
    assert!(screen.invalidated);
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("HISTORY_LINE_05"), "upper viewport row missing: {text:?}");
    assert!(text.contains("HISTORY_LINE_19"), "lower viewport row missing: {text:?}");
    assert!(!text.contains("\x1b[2J"), "tmux would save the old tool rows to scrollback");
}

#[test]
fn repaint_main_viewport_is_noop_when_scrollback_is_empty() {
    let above = crate::terminal::scrollback::Scrollback::default();
    let mut screen = Screen::pinned();
    screen.top = Some(15);
    screen.invalidated = false;

    let mut out = Vec::new();
    let repainted = repaint_main_viewport_to(&mut out, &above, &mut screen, 5, 80, 20).unwrap();
    assert!(!repainted);
    assert!(out.is_empty());
    assert!(!screen.invalidated);
}

#[test]
#[ignore = "requires an interactive terminal"]
fn history_submission_terminal_fixture() {
    let mut editor = PromptEditor::default();
    editor.set_draft(
        (0..80)
            .map(|i| format!("FIRST_INPUT_{i:02}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let first = editor.readline("❯ ").unwrap();
    assert!(matches!(first, Some(super::super::PromptEvent::Line(_))));
    let history = crate::terminal::scrollback::Scrollback::snapshot();
    assert!(history
        .all()
        .iter()
        .any(|row| row.contains("FIRST_INPUT_00")));
    assert!(history
        .all()
        .iter()
        .any(|row| row.contains("click to expand")));
    editor.set_draft("SECOND_INPUT".into());
    editor.readline("❯ ").unwrap();
    let history = crate::terminal::scrollback::Scrollback::snapshot();
    assert!(history
        .all()
        .iter()
        .any(|row| row.contains("FIRST_INPUT_00")));
    assert!(history.all().iter().any(|row| row.contains("SECOND_INPUT")));
    editor.readline("❯ ").unwrap();
}
#[test]
fn slash_menu_overlay_restores_background_without_scrolling() {
    let mut overlay = CommandOverlay::default();
    let background: Vec<String> = (0..24).map(|i| format!("message {i}")).collect();
    let menu = vec![
        ("/help".into(), TextStyle::Selected),
        ("/resume".into(), TextStyle::Muted),
    ];
    let mut output = Vec::new();
    overlay
        .draw_to(&mut output, &menu, 20, &background)
        .unwrap();
    assert!(!output.contains(&b'\n'));
    assert_eq!(overlay.top, 18);
    output.clear();
    overlay
        .draw_to(&mut output, &menu, 20, &background)
        .unwrap();
    assert!(output.is_empty());
    overlay.draw_to(&mut output, &[], 0, &[]).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("message 18"));
    assert!(output.contains("message 19"));
    assert!(!output.contains('\n'));
}

#[test]
fn slash_menu_overlay_updates_in_place_without_flashing_background_rules() {
    let mut terminal = vt100::Parser::new(24, 80, 0);
    let rule = "─".repeat(40);
    let mut background: Vec<String> = (0..24).map(|i| format!("message {i}")).collect();
    background[16] = rule.clone();
    background[18] = rule.clone();
    for (row, text) in background.iter().enumerate() {
        terminal.process(format!("\x1b[{};1H{text}\x1b[K", row + 1).as_bytes());
    }
    let original: Vec<String> = terminal.screen().rows(0, 80).collect();

    let mut overlay = CommandOverlay::default();
    let initial = vec![
        ("/clear".into(), TextStyle::Selected),
        ("/compact".into(), TextStyle::Muted),
        ("/config".into(), TextStyle::Muted),
        ("/context".into(), TextStyle::Muted),
        ("/copy".into(), TextStyle::Muted),
    ];
    let mut output = Vec::new();
    overlay
        .draw_to(&mut output, &initial, 20, &background)
        .unwrap();
    terminal.process(&output);
    assert_eq!(overlay.top, 15);
    assert!(!String::from_utf8_lossy(&output).contains(&rule));

    // Typing another character keeps the same 5-row span: covered
    // background rules must never be rewritten, and unchanged rows stay put.
    let narrowed = vec![
        ("/compact".into(), TextStyle::Selected),
        ("/config".into(), TextStyle::Muted),
        ("/context".into(), TextStyle::Muted),
        ("/copy".into(), TextStyle::Muted),
        ("/cost".into(), TextStyle::Muted),
    ];
    output.clear();
    overlay
        .draw_to(&mut output, &narrowed, 20, &background)
        .unwrap();
    let diff = String::from_utf8(output.clone()).unwrap();
    assert!(diff.contains("\x1b[?25l") && diff.contains("\x1b[?25h"));
    assert!(
        !diff.contains(&rule),
        "covered background rule must not flash during in-place update: {diff:?}"
    );
    assert!(!diff.contains("message 15"));
    assert!(!diff.contains("message 19"));
    terminal.process(&output);
    assert_eq!(terminal.screen().rows(0, 80).nth(15).unwrap().trim(), "/compact");
    assert_eq!(terminal.screen().rows(0, 80).nth(19).unwrap().trim(), "/cost");

    // Shrinking to 1 row restores only exposed rows (15..19) and overwrites
    // row 19 directly without flashing message 19 first.
    let empty_match = vec![("  No commands match \"/cx\"".into(), TextStyle::Muted)];
    output.clear();
    overlay
        .draw_to(&mut output, &empty_match, 20, &background)
        .unwrap();
    let shrink = String::from_utf8(output.clone()).unwrap();
    assert!(shrink.contains("message 15"));
    assert!(shrink.contains(&rule));
    assert!(
        !shrink.contains("message 19"),
        "row still covered by menu must not flash its background: {shrink:?}"
    );
    terminal.process(&output);
    assert_eq!(terminal.screen().rows(0, 80).nth(16).unwrap().trim(), rule);
    assert!(terminal
        .screen()
        .rows(0, 80)
        .nth(19)
        .unwrap()
        .contains("No commands match"));

    // Clearing restores the last covered row so the screen matches the original.
    output.clear();
    overlay.clear_to(&mut output).unwrap();
    terminal.process(&output);
    assert_eq!(terminal.screen().rows(0, 80).collect::<Vec<_>>(), original);
}

#[test]
fn slash_menu_overlay_keeps_editing_keys_in_place_and_clears_layout_events() {
    let key = |code, modifiers| crossterm::event::KeyEvent::new(code, modifiers);
    assert!(keeps_overlay_in_place(
        key(KeyCode::Char('c'), KeyModifiers::NONE),
        false,
        true,
        false,
        false,
        false
    ));
    assert!(keeps_overlay_in_place(
        key(KeyCode::Backspace, KeyModifiers::NONE),
        false,
        true,
        false,
        false,
        false
    ));
    assert!(keeps_overlay_in_place(
        key(KeyCode::Down, KeyModifiers::NONE),
        false,
        true,
        false,
        false,
        false
    ));
    assert!(keeps_overlay_in_place(
        key(KeyCode::Enter, KeyModifiers::NONE),
        false,
        true,
        false,
        false,
        false
    ));
    assert!(!keeps_overlay_in_place(
        key(KeyCode::Enter, KeyModifiers::NONE),
        false,
        true,
        true,
        false,
        false
    ));
    assert!(!keeps_overlay_in_place(
        key(KeyCode::Char('c'), KeyModifiers::CONTROL),
        false,
        true,
        false,
        false,
        false
    ));
    assert!(!keeps_overlay_in_place(
        key(KeyCode::Char('o'), KeyModifiers::CONTROL),
        false,
        true,
        false,
        false,
        false
    ));
    assert!(!keeps_overlay_in_place(
        key(KeyCode::BackTab, KeyModifiers::SHIFT),
        false,
        true,
        false,
        false,
        false
    ));
    assert!(!keeps_overlay_in_place(
        key(KeyCode::Char('c'), KeyModifiers::NONE),
        false,
        true,
        false,
        true,
        false
    ));

    let mut screen = Screen::pinned();
    let lines = frame_lines();
    assert!(screen.needs_cursor_position());
    assert!(screen.will_reposition(lines.len(), 20));
    screen
        .draw_pinned_to(&mut Vec::new(), &lines, 1, 3, 20, 4)
        .unwrap();
    assert!(!screen.needs_cursor_position());
    assert!(!screen.will_reposition(lines.len(), 20));
    assert!(screen.will_reposition(lines.len() + 1, 20));
    assert!(screen.will_reposition(lines.len() - 1, 20));
    screen.invalidated = true;
    assert!(screen.will_reposition(lines.len(), 20));
    screen.reflow();
    assert!(screen.needs_cursor_position());
}

#[test]
fn watched_pastes_preserve_instructions_and_expand_only_at_the_cursor() {
    let mut editor = PromptEditor::default();
    let first = "中".repeat(1500);
    let second = "y".repeat(4096);
    let text = format!("前{first}和{second}后");
    let start = "前".len();
    let middle = start + first.len() + "和".len();
    editor.insert_into_draft(&super::super::WatchedInput {
        text: text.clone(),
        pastes: vec![start..start + first.len(), middle..middle + second.len()],
    });
    let mut buffer = editor.resume_buffer();
    assert_eq!(buffer.text(), text);
    buffer.cursor = 0;
    buffer.insert("ab");
    buffer.cut(0..1);
    let (shown, pos) = buffer.pastes.display(&buffer.chars, 1);
    assert_eq!(pos, 1);
    assert_eq!(
        shown.iter().collect::<String>(),
        "b前[Pasted Content 1500 chars]和[Pasted Content 4096 chars]后"
    );
    let (shown, _) = buffer.pastes.display(&buffer.chars, 3);
    assert_eq!(
        shown.iter().collect::<String>(),
        format!("b前{first}和[Pasted Content 4096 chars]后")
    );
}

#[test]
fn permission_cycle_preserves_multiline_unicode_draft_cursor_and_history() {
    let mut editor = PromptEditor::default();
    editor.history.push("previous".into());
    let mut buffer = InputText::default();
    buffer.set("hello ");
    assert!(buffer.paste("中文\nworld\nthird").is_none());
    buffer.cursor = 3;
    editor.preserve_cycle_draft(&buffer);
    editor.set_permission_mode("plan".into());
    let restored = editor.resume_buffer();
    assert_eq!(restored.chars, buffer.chars);
    assert_eq!(restored.cursor, 3);
    assert_eq!(restored.pastes, buffer.pastes);
    assert_eq!(editor.history, vec!["previous"]);
    assert!(editor.pending_draft.is_empty());
}

#[test]
fn streaming_detail_appends_preserve_other_allocations_and_defer_wrapping() {
    let mut panel = super::DetailsPanel::default();
    panel.update_entries(vec![
        ("Read".into(), "tool output".repeat(4096)),
        ("Thinking".into(), String::new()),
    ]);
    let tool_pointer = panel.entries[0].1.as_ptr();
    let mut expected = String::new();
    for _ in 0..3000 {
        panel.append_body(1, "中文🦀\n");
        expected.push_str("中文🦀\n");
        assert_eq!(panel.entries[0].1.as_ptr(), tool_pointer);
        assert!(panel.wrapped.is_empty());
    }
    assert_eq!(panel.entries[1].1, expected);
    panel.toggle();
    panel.render(80, 12);
    assert_eq!(panel.cached_width, 80);
    let cached_lines = panel.wrapped.len();
    panel.append_body(1, "");
    assert_eq!(panel.cached_width, 80);
    assert_eq!(panel.wrapped.len(), cached_lines);
    panel.append_body(1, "latest");
    panel.render(80, 12);
    assert!(panel.wrapped.iter().any(|line| line == "latest"));
    assert_eq!(panel.entries[0].1.as_ptr(), tool_pointer);
}

use super::*;
#[test]
fn background_label_counts_shells_and_monitors() {
    assert_eq!(background_label(0, 0, 0), None);
    assert_eq!(background_label(1, 0, 0).as_deref(), Some("1 shell \u{b7} \u{2193} to manage"));
    assert_eq!(background_label(3, 0, 0).as_deref(), Some("3 shells \u{b7} \u{2193} to manage"));
    assert_eq!(background_label(0, 1, 0).as_deref(), Some("1 monitor \u{b7} \u{2193} to manage"));
    assert_eq!(background_label(4, 2, 0).as_deref(), Some("4 shells, 2 monitors \u{b7} \u{2193} to manage"));
    assert_eq!(
        background_label(1, 2, 1).as_deref(),
        Some("1 shell, 2 monitors, 1 cron \u{b7} \u{2193} to manage")
    );
    assert_eq!(background_label(0, 0, 1).as_deref(), Some("1 cron \u{b7} \u{2193} to manage"));
    assert_eq!(background_label(0, 0, 2).as_deref(), Some("2 crons \u{b7} \u{2193} to manage"));
}

#[test]
fn editor_keeps_right_click_events_for_selection_copy() {
    assert!(editor_mouse_event(MouseEventKind::Down(MouseButton::Right)));
    assert!(editor_mouse_event(MouseEventKind::Up(MouseButton::Right)));
    assert!(editor_mouse_event(MouseEventKind::Down(MouseButton::Left)));
    assert!(!editor_mouse_event(MouseEventKind::Moved));
}

#[test]
fn status_footer_keeps_the_background_label_visible() {
    let status = "bypass permissions on";
    let effort = "deepseek-flash default \u{b7} /home/dev/code/deepseek-code-dev/runs/monitor-tool/proj \u{b7} Monitor tool with a long title";
    let footer = status_footer(status, effort, Some("1 monitor \u{b7} \u{2193} to manage"), 120);
    assert!(
        footer.ends_with("\u{b7} 1 monitor \u{b7} \u{2193} to manage"),
        "hint is clipped: {footer}"
    );
    assert!(footer.width() <= 120, "footer is too wide: {footer:?}");
    assert!(footer.contains('\u{2026}'), "effort is not shortened: {footer}");
    assert_eq!(status_footer(status, effort, None, 120), format!("{status} {effort}"));
    assert_eq!(
        status_footer(status, "flash", Some("1 shell \u{b7} \u{2193} to manage"), 120),
        "bypass permissions on flash \u{b7} 1 shell \u{b7} \u{2193} to manage"
    );
}

#[test]
fn background_footer_appends_counts_after_configured_fields() {
    let status = crate::terminal::status_bar::StatusBarData {
        current_dir: "/project".into(),
        thread_name: Some("Session".into()),
        items: ["current-dir", "session-name", "permission-mode"]
            .map(str::to_owned)
            .to_vec(),
        ..Default::default()
    };
    for (shells, monitors, expected) in [
        (0, 0, "/project | Session | bypass"),
        (1, 0, "/project | Session | bypass | 1 shell · ↓ to manage"),
        (
            0,
            2,
            "/project | Session | bypass | 2 monitors · ↓ to manage",
        ),
        (
            4,
            2,
            "/project | Session | bypass | 4 shells, 2 monitors · ↓ to manage",
        ),
    ] {
        let hint = background_label(shells, monitors, 0);
        assert_eq!(
            status.render_lines("bypass", hint.as_deref(), None, 100),
            [expected]
        );
    }
    let hint = background_label(1, 1, 0);
    assert_eq!(
        status.render_lines("bypass", hint.as_deref(), None, 52),
        [
            "/project",
            "Session | bypass | 1 shell, 1 monitor · ↓ to manage"
        ]
    );
    assert_eq!(
        status.render_lines("bypass", hint.as_deref(), None, 9),
        ["/project", "bypass | "]
    );
    let hint = background_label(1, 2, 1);
    assert_eq!(
        status.render_lines("bypass", hint.as_deref(), None, 100),
        ["/project | Session | bypass | 1 shell, 2 monitors, 1 cron · ↓ to manage"]
    );
}

#[test]
fn history_position_label_renders_inside_top_border() {
    assert_eq!(history_position_label(0, 0), None);
    assert_eq!(history_position_label(100, 100), None);
    assert_eq!(history_position_label(0, 100).as_deref(), Some("History 1/100"));
    assert_eq!(history_position_label(83, 100).as_deref(), Some("History 84/100"));
    assert_eq!(history_position_label(99, 100).as_deref(), Some("History 100/100"));
    assert_eq!(top_border_with_label(10, None, None, false), "─".repeat(10));
    let border = top_border_with_label(30, history_position_label(83, 100).as_deref(), None, false);
    assert!(border.starts_with("\u{2500}\u{2500} History 84/100 "), "{border:?}");
    assert_eq!(border.width(), 30);
}

#[test]
fn context_note_takes_priority_on_the_composer_border() {
    let mut note = crate::terminal::status_bar::ContextNote {
        text: "12% until auto-compact".into(),
        warning: false,
    };
    for width in [0, 12, 27, 40, 60, 80, 160] {
        for history in ["History 12/100", "历史记录 12/100"] {
            let line = top_border_with_label(width, Some(history), Some(&note), false);
            assert_eq!(line.width(), width);
            assert_eq!(line.ends_with(" 12% until auto-compact ──"), width >= 28);
            assert_eq!(line.contains(history), width >= 60);
        }
    }
    let muted = top_border_with_label(80, None, Some(&note), true);
    assert!(muted.contains(&SetForegroundColor(crate::terminal::style::muted()).to_string()));
    note.warning = true;
    let warning = top_border_with_label(80, None, Some(&note), true);
    assert!(warning.contains(&SetForegroundColor(crossterm::style::Color::Yellow).to_string()));
}

#[test]
fn footer_picks_up_a_monitor_started_after_the_prompt_opened() {
    let mut editor = PromptEditor::default();
    assert_eq!((editor.shells, editor.monitors, editor.crons), (0, 0, 0));
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&calls);
    editor.set_background_counter(Box::new(move || {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (0, 1, 0)
    }));
    // The monitor starts after the prompt opened; the first poll catches it.
    let mut last = std::time::Instant::now();
    let polled = last + std::time::Duration::from_secs(1);
    assert!(editor.poll_background(&mut last, polled));
    assert_eq!(editor.monitors, 1);
    assert_eq!(
        background_label(editor.shells, editor.monitors, editor.crons).as_deref(),
        Some("1 monitor \u{b7} \u{2193} to manage")
    );
    // Within the poll interval the counter is not called again.
    assert!(!editor.poll_background(
        &mut last,
        polled + std::time::Duration::from_millis(500)
    ));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn observed_running_tools_follow_history_without_becoming_history() {
    let mut editor = PromptEditor::default();
    let mut above = crate::terminal::scrollback::Scrollback::default();
    above.push("previous result".into(), None);
    editor.observation_status = crate::worker_frontend::observation_status(
        None, true, Some("○ #10 Bash(first)\n○ #11 Bash(second)"),
    );
    assert!(editor.observation_history_rows(&above, 80).ends_with(&[
        "previous result".into(), "○ #10 Bash(first)".into(), "○ #11 Bash(second)".into(),
    ]));
    above.push("● #10 Bash(first)".into(), None);
    editor.observation_status = crate::worker_frontend::observation_status(None, true, Some("○ #11 Bash(second)"));
    assert!(editor.observation_history_rows(&above, 80).ends_with(&[
        "previous result".into(), "● #10 Bash(first)".into(), "○ #11 Bash(second)".into(),
    ]));
    editor.observation_status = None;
    assert_eq!(editor.observation_history_rows(&above, 80), above.presentation());
    assert!(!above.all().join("\n").contains('○'));
}

#[test]
fn observed_completed_tool_uses_the_rich_numbered_block_once() {
    let _presentation = crate::terminal::presentation::scoped(false, true);
    use crate::observe::ToolUpdate;
    let mut above = crate::terminal::scrollback::Scrollback::default();
    let mut out = Vec::new();
    let tool = ToolUpdate {
        id: "observed".into(),
        segment: "segment".into(),
        number: 3,
        name: "Read".into(),
        input: Some(r#"{"file_path":"src/main.rs"}"#.into()),
        output: "1\tline one\n".into(),
        is_error: false,
        elapsed: Some(std::time::Duration::from_millis(2050)),
    };
    write_observed_tool(&mut out, &mut above, &tool, None, None).unwrap();
    let text = String::from_utf8(out).unwrap();
    let text = crate::terminal::tool_view::plain_terminal_text(&text);
    assert_eq!(text.trim_end(), "● #3 Read(src/main.rs) • 2.05s (click to preview)");
    assert_eq!(above.all().len(), 1);
    assert!(above.toggle_history(0));
    let expanded = crate::terminal::tool_view::plain_terminal_text(&above.all().join("\n"));
    assert_eq!(
        expanded,
        "● #3 Read(src/main.rs)\n  ────────────────────────────────────────\n  ⎿  1 line one\n  • 2.05s (click to collapse)"
    );
    assert!(above.toggle_history(0));
    assert_eq!(above.all().len(), 1);
}

#[test]
fn observed_edit_preview_uses_the_same_collapsed_change() {
    let _presentation = crate::terminal::presentation::scoped(false, true);
    use crate::observe::ToolUpdate;
    let mut above = crate::terminal::scrollback::Scrollback::default();
    let mut out = Vec::new();
    let output = serde_json::json!({
        "success": true,
        "file_change": {
            "version": 1,
            "verified": true,
            "path": "src/main.rs",
            "added": 1,
            "removed": 1,
            "rows": [
                {"kind":"removed","old_line":1,"text":"old"},
                {"kind":"added","new_line":1,"text":"new"}
            ]
        }
    })
    .to_string();
    let tool = ToolUpdate {
        id: "observed".into(),
        segment: "segment".into(),
        number: 1,
        name: "Edit".into(),
        input: Some(r#"{"file_path":"src/main.rs"}"#.into()),
        output,
        is_error: false,
        elapsed: Some(std::time::Duration::from_millis(440)),
    };
    write_observed_tool(&mut out, &mut above, &tool, None, None).unwrap();
    let text = String::from_utf8(out).unwrap();
    let text = crate::terminal::tool_view::plain_terminal_text(&text);
    assert!(text.contains("#1 Updated src/main.rs (+1 -1)"), "{text:?}");
    assert_eq!(text.matches("0.44s").count(), 1);
    assert!(above.toggle_history(0));
    assert_eq!(above.all().join("\n").matches("0.44s").count(), 1);
    assert!(text.contains("(click to expand)"), "{text:?}");
    assert!(!text.contains("(click to collapse)"), "{text:?}");
}

#[test]
fn observed_consecutive_text_batches_do_not_insert_blank_rows() {
    use crate::observe::Update;
    let mut editor = PromptEditor::default();
    let mut above = crate::terminal::scrollback::Scrollback::default();
    let mut out = Vec::new();
    for text in ["PART_ONE", "PART_TWO", "PART_THREE"] {
        editor
            .apply_observation(
                super::super::ObservationMessage::Updates(vec![Update::Text {
                    segment: "segment".into(),
                    lines: vec![text.into()],
                }]),
                &mut out,
                &mut above,
                80,
            )
            .unwrap();
    }
    let rows: Vec<String> = above
        .all()
        .iter()
        .map(|line| crate::terminal::tool_view::plain_terminal_text(line))
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(rows.len(), 3, "no blank separators between parts: {rows:?}");
    assert!(rows[0].starts_with("\u{25cf} PART_ONE"), "{rows:?}");
    assert!(rows[1].starts_with("  PART_TWO"), "{rows:?}");
    assert!(rows[2].starts_with("  PART_THREE"), "{rows:?}");
}

#[test]
fn observed_text_after_a_tool_keeps_the_single_answer_prefix() {
    let _presentation = crate::terminal::presentation::scoped(false, true);
    use crate::observe::{ToolUpdate, Update};
    let mut editor = PromptEditor::default();
    let mut above = crate::terminal::scrollback::Scrollback::default();
    let mut out = Vec::new();
    for message in [
        Update::Text { segment: "segment".into(), lines: vec!["before tool".into()] },
        Update::Tool(ToolUpdate {
            id: "observed".into(),
            segment: "segment".into(),
            number: 1,
            name: "Read".into(),
            input: Some(r#"{"file_path":"fixture.txt"}"#.into()),
            output: "contents".into(),
            is_error: false,
            elapsed: None,
        }),
        Update::Text { segment: "segment".into(), lines: vec!["after tool".into()] },
    ] {
        editor
            .apply_observation(
                super::super::ObservationMessage::Updates(vec![message]),
                &mut out,
                &mut above,
                80,
            )
            .unwrap();
    }
    let rows: Vec<String> = above
        .all()
        .iter()
        .map(|line| crate::terminal::tool_view::plain_terminal_text(line))
        .collect();
    assert!(
        rows.iter().any(|row| row.starts_with("\u{25cf} before tool")),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.starts_with("  after tool")),
        "no second glyph: {rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.starts_with("\u{25cf} after tool")),
        "{rows:?}"
    );
}

#[test]
fn observed_markdown_gets_one_answer_prefix_and_hanging_indent() {
    use crate::observe::Update;
    let mut editor = PromptEditor::default();
    let mut above = crate::terminal::scrollback::Scrollback::default();
    let mut out = Vec::new();
    editor
        .apply_observation(
            super::super::ObservationMessage::Updates(vec![
                Update::Text {
                    segment: "segment".into(),
                    lines: vec!["# Heading".into(), "body line".into()],
                },
                Update::Finish,
            ]),
            &mut out,
            &mut above,
            80,
        )
        .unwrap();
    let rows: Vec<String> = above
        .all()
        .iter()
        .map(|line| crate::terminal::tool_view::plain_terminal_text(line))
        .collect();
    let heading = rows
        .iter()
        .position(|row| row.contains("Heading"))
        .expect("heading row");
    assert!(
        rows[heading].starts_with("\u{25cf} "),
        "first answer row keeps the glyph: {rows:?}"
    );
    let body = rows
        .iter()
        .position(|row| row.contains("body line"))
        .expect("body row");
    assert!(
        rows[body].starts_with("  "),
        "later rows hang under the answer: {rows:?}"
    );
}

#[test]
fn observed_todos_count_all_items_but_only_draw_rows_that_fit() {
    let mut todos = vec![("修改文档\n".into(), "in_progress".into())];
    todos.extend((2..=13).map(|n| (format!("item {n}"), "pending".into())));
    todos.push(("done".into(), "completed".into()));
    let rows = pinned_rows(&todos, 80, 3);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, "Todos (1 completed, 1 in progress, 12 to do)");
    assert_eq!(rows[1], ("[~]  #1  修改文档".into(), TextStyle::Selected));
    assert_eq!(rows[2], ("[ ]  #2  item 2".into(), TextStyle::Plain));
    assert_eq!(pinned_rows(&todos[12..], 80, 3)[2].0, "[x]  #2  done");
    assert!(pinned_rows(&todos[13..], 80, 2).is_empty());
    assert_eq!(pinned_rows(&todos, 80, 24).len(), 15);
    assert_eq!(pinned_rows(&todos, 12, 2)[1].0, "[~]  #1  修");
    assert!(pinned_rows(&todos, 80, 0).is_empty());
    assert!(pinned_rows(&[], 80, 8).is_empty());
}

#[test]
fn observed_todos_refresh_on_writes_not_on_failed_calls_or_activity_labels() {
    use super::super::ObservationMessage;
    use crate::observe::{ToolUpdate, Update};
    let tool = |name: &str, is_error, output: &str| {
        Update::Tool(ToolUpdate {
            id: "observed".into(),
            segment: "segment".into(),
            number: 1,
            name: name.into(),
            input: None,
            output: output.into(),
            is_error,
            elapsed: None,
        })
    };
    assert!(!observations_refresh_todos(&[
        ObservationMessage::Status(Some("Running TodoWrite".into())),
        ObservationMessage::Updates(vec![
            tool("TodoWrite", true, ""),
            tool("TodoRead", false, ""),
            tool("Bash", false, "No todos."),
        ]),
    ]));
    assert!(observations_refresh_todos(&[ObservationMessage::Updates(
        vec![tool("Read", false, ""), tool("TodoWrite", false, "")]
    )]));
    assert!(observations_refresh_todos(&[ObservationMessage::Updates(
        vec![tool("Bash", true, r#"Error: {"todo_snapshot":[]}"#)]
    )]));
}

#[test]
fn observation_state_updates_do_not_write_or_close_the_scrollback() {
    use crate::observe::Update;
    assert!(!observations_write_scrollback(&[
        super::super::ObservationMessage::Status(Some("● Read-only".into())),
        super::super::ObservationMessage::Transcript(Vec::new()),
        super::super::ObservationMessage::Reset,
        super::super::ObservationMessage::Updates(Vec::new()),
    ]));
    assert!(observations_write_scrollback(&[
        super::super::ObservationMessage::Status(None),
        super::super::ObservationMessage::Updates(vec![Update::Finish]),
    ]));

    let mut editor = PromptEditor::default();
    editor.observation_status = Some("● Read-only".into());
    editor
        .observed_text
        .push(ObservedMarkdown::new("segment".into()));
    editor.transcript_printed = true;
    let mut above = crate::terminal::scrollback::Scrollback::default();
    above.push("already visible".into(), None);
    let before = above.all();
    let mut out = Vec::new();
    for message in [
        super::super::ObservationMessage::Status(Some("● Read-only · occupied".into())),
        super::super::ObservationMessage::Transcript(Vec::new()),
        super::super::ObservationMessage::Reset,
    ] {
        editor
            .apply_observation(message, &mut out, &mut above, 80)
            .unwrap();
    }
    assert!(
        out.is_empty(),
        "state-only updates wrote to the terminal: {:?}",
        String::from_utf8_lossy(&out)
    );
    assert_eq!(above.all(), before, "state-only updates changed scrollback");
    assert!(editor.observation_status.is_none());
    assert!(editor.observed_text.is_empty());
    assert!(!editor.transcript_printed);

    // A real update still writes the conversation row it carries.
    editor
        .apply_observation(
            super::super::ObservationMessage::Updates(vec![Update::Text {
                segment: "segment".into(),
                lines: vec!["streamed".into()],
            }]),
            &mut out,
            &mut above,
            80,
        )
        .unwrap();
    assert!(!out.is_empty());
    assert!(above
        .all()
        .iter()
        .any(|row| crate::terminal::tool_view::plain_terminal_text(row).contains("streamed")));
}

#[test]
fn observed_fenced_block_split_across_polls_renders_once_without_the_fence() {
    use crate::observe::Update;
    let mut editor = PromptEditor::default();
    let mut above = crate::terminal::scrollback::Scrollback::default();
    let mut out = Vec::new();
    editor
        .apply_observation(
            super::super::ObservationMessage::Updates(vec![Update::Text {
                segment: "segment".into(),
                lines: vec!["```rust".into(), "fn main() {}".into()],
            }]),
            &mut out,
            &mut above,
            80,
        )
        .unwrap();
    assert!(
        above.all().is_empty(),
        "the open fence was rendered early: {:?}",
        above.all()
    );
    editor
        .apply_observation(
            super::super::ObservationMessage::Updates(vec![Update::Text {
                segment: "segment".into(),
                lines: vec!["```".into()],
            }]),
            &mut out,
            &mut above,
            80,
        )
        .unwrap();
    let rows: Vec<String> = above
        .all()
        .iter()
        .map(|row| crate::terminal::tool_view::plain_terminal_text(row))
        .collect();
    assert_eq!(
        rows.iter().filter(|row| row.contains("fn main() {}")).count(),
        1,
        "{rows:?}"
    );
    assert!(rows.iter().all(|row| !row.contains("```")), "{rows:?}");
}

#[test]
fn observed_table_split_across_polls_keeps_header_and_rows_together() {
    use crate::observe::Update;
    let mut editor = PromptEditor::default();
    let mut above = crate::terminal::scrollback::Scrollback::default();
    let mut out = Vec::new();
    editor
        .apply_observation(
            super::super::ObservationMessage::Updates(vec![Update::Text {
                segment: "segment".into(),
                lines: vec!["| Name | Lines |".into()],
            }]),
            &mut out,
            &mut above,
            80,
        )
        .unwrap();
    assert!(
        above.all().is_empty(),
        "a header was committed before its delimiter row: {:?}",
        above.all()
    );
    editor
        .apply_observation(
            super::super::ObservationMessage::Updates(vec![Update::Text {
                segment: "segment".into(),
                lines: vec!["|---|---:|".into(), "| a.rs | 3 |".into(), String::new()],
            }]),
            &mut out,
            &mut above,
            80,
        )
        .unwrap();
    let rows: Vec<String> = above
        .all()
        .iter()
        .map(|row| crate::terminal::tool_view::plain_terminal_text(row))
        .collect();
    assert!(
        rows.iter()
            .any(|row| row.contains("Name") && row.contains("Lines")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|row| row.contains("a.rs") && row.contains("3")),
        "{rows:?}"
    );
    assert!(
        !rows.iter().any(|row| row.contains("| Name")),
        "the table header stayed plain text: {rows:?}"
    );
}

#[test]
fn observed_plain_paragraph_streams_within_one_poll() {
    use crate::observe::Update;
    let mut editor = PromptEditor::default();
    let mut above = crate::terminal::scrollback::Scrollback::default();
    let mut out = Vec::new();
    editor
        .apply_observation(
            super::super::ObservationMessage::Updates(vec![Update::Text {
                segment: "segment".into(),
                lines: vec!["first part".into(), "second part".into()],
            }]),
            &mut out,
            &mut above,
            80,
        )
        .unwrap();
    let rows: Vec<String> = above
        .all()
        .iter()
        .map(|row| crate::terminal::tool_view::plain_terminal_text(row))
        .collect();
    assert!(rows.iter().any(|row| row.contains("first part")), "{rows:?}");
    assert!(rows.iter().any(|row| row.contains("second part")), "{rows:?}");
}

fn frame_lines() -> Vec<DisplayLine> {
    vec![
        ("????".into(), TextStyle::Muted),
        ("> /".into(), TextStyle::Plain),
        ("/help".into(), TextStyle::Selected),
        ("/model".into(), TextStyle::Muted),
    ]
}

#[test]
fn unchanged_editor_frame_never_clears_or_scrolls() {
    let mut screen = Screen::default();
    let lines = frame_lines();
    screen.draw_to(&mut Vec::new(), &lines, 1, 3).unwrap();
    let mut output = Vec::new();
    screen.draw_to(&mut output, &lines, 1, 2).unwrap();
    assert_eq!(String::from_utf8(output).unwrap(), "\x1b[3G");
}

#[test]
fn top_anchored_frame_starts_at_row_zero_without_scrolling() {
    let mut screen = Screen::top_anchored();
    let lines: Vec<DisplayLine> = (0..5)
        .map(|index| (format!("line {index}"), TextStyle::Plain))
        .collect();
    let mut out = Vec::new();
    screen.draw_top_anchored_to(&mut out, &lines, 0, 1, 24).unwrap();
    let output = String::from_utf8(out).unwrap();
    assert!(output.starts_with("\x1b[1;1H"), "{output:?}");
    assert!(output.contains("line 0") && output.contains("line 4"), "{output:?}");
    assert!(!output.contains('\n'), "{output:?}");
    // An unchanged redraw only moves the cursor.
    let mut out = Vec::new();
    screen.draw_top_anchored_to(&mut out, &lines, 0, 1, 24).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "\x1b[1;2H");
}

#[test]
fn top_anchored_tab_switch_clears_a_taller_frame_without_jumping() {
    let mut screen = Screen::top_anchored();
    let tall: Vec<DisplayLine> = std::iter::once(("Tall".to_owned(), TextStyle::Accent))
        .chain((1..20).map(|index| (format!("tall row {index}"), TextStyle::Plain)))
        .collect();
    screen
        .draw_top_anchored_to(&mut Vec::new(), &tall, 0, 1, 24)
        .unwrap();
    assert_eq!(screen.height, 20);

    let short: Vec<DisplayLine> = std::iter::once(("Short".to_owned(), TextStyle::Accent))
        .chain((1..5).map(|index| (format!("short row {index}"), TextStyle::Plain)))
        .collect();
    let mut out = Vec::new();
    screen
        .draw_top_anchored_to(&mut out, &short, 0, 1, 24)
        .unwrap();
    let output = String::from_utf8(out).unwrap();
    assert!(output.starts_with("\x1b[1;1H"), "{output:?}");
    assert!(output.contains("\x1b[6;1H\x1b[J"), "{output:?}");
    assert!(!output.contains('\n'), "{output:?}");
    assert_eq!(screen.height, 5);

    // Switching back repaints the header at row 0 and grows downward.
    let mut out = Vec::new();
    screen
        .draw_top_anchored_to(&mut out, &tall, 0, 1, 24)
        .unwrap();
    let output = String::from_utf8(out).unwrap();
    assert!(output.starts_with("\x1b[1;1H"), "{output:?}");
    assert!(output.contains("tall row 19"), "{output:?}");
    assert!(!output.contains('\n'), "{output:?}");
    assert_eq!(screen.height, 20);
}

#[test]
fn top_anchored_frame_drops_rows_below_the_terminal() {
    let mut screen = Screen::top_anchored();
    let lines: Vec<DisplayLine> = (0..30)
        .map(|index| (format!("row {index}"), TextStyle::Plain))
        .collect();
    let mut out = Vec::new();
    screen
        .draw_top_anchored_to(&mut out, &lines, 25, 0, 10)
        .unwrap();
    let output = String::from_utf8(out).unwrap();
    assert!(!output.contains("row 10"), "{output:?}");
    assert_eq!(screen.height, 10);
    // The requested row is remembered, but the terminal cursor stays visible.
    assert_eq!(screen.cursor_row, 25);
    assert!(output.ends_with("\x1b[10;1H"), "{output:?}");
}

#[test]
fn top_anchored_erase_returns_to_row_zero() {
    let mut screen = Screen::top_anchored();
    let lines = frame_lines();
    screen
        .draw_top_anchored_to(&mut Vec::new(), &lines, 0, 1, 24)
        .unwrap();
    let mut out = Vec::new();
    screen.erase(&mut out).unwrap();
    let output = String::from_utf8(out).unwrap();
    assert!(output.starts_with("\x1b[1;1H\x1b[J"), "{output:?}");
    assert_eq!(screen.height, 0);
    assert_eq!(screen.cursor_row, 0);
    assert!(screen.previous.is_empty());
}

#[test]
fn relative_picker_redraws_unchanged_rows_after_erase() {
    let mut screen = Screen::default();
    let mut lines = [
        ("Select model".into(), TextStyle::Accent),
        ("⌕ glm".into(), TextStyle::Plain),
        (
            "GLM-5.2  opencode-go:glm-5.2(high)".into(),
            TextStyle::Selected,
        ),
        ("Enter to switch".into(), TextStyle::Muted),
    ];
    screen.draw_to(&mut Vec::new(), &lines, 1, 5).unwrap();
    screen.erase(&mut Vec::new()).unwrap();
    lines[2].0 = "GLM-5.2  opencode-go:glm-5.2(xhigh)".into();
    let mut output = Vec::new();
    screen.draw_to(&mut output, &lines, 1, 5).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert_eq!(output.matches('\n').count(), lines.len() - 1);
    for (text, _) in lines {
        assert!(output.contains(&text), "{output:?}");
    }
}

#[test]
fn shrinking_editor_clears_removed_menu_once_without_newlines() {
    let mut screen = Screen::default();
    let lines = frame_lines();
    screen.draw_to(&mut Vec::new(), &lines, 1, 3).unwrap();
    let mut output = Vec::new();
    screen.draw_to(&mut output, &lines[..2], 1, 3).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(!output.contains('\n'));
    assert_eq!(output.matches("\x1b[K").count(), 2);
    let mut output = Vec::new();
    screen.draw_to(&mut output, &lines[..2], 1, 3).unwrap();
    assert!(!String::from_utf8(output).unwrap().contains("\x1b[K"));
}

#[test]
fn selection_repaints_changed_rows_and_growth_allocates_only_extra_rows() {
    let mut screen = Screen::default();
    let mut lines = frame_lines();
    screen.draw_to(&mut Vec::new(), &lines[..3], 1, 3).unwrap();
    lines[2].1 = TextStyle::Muted;
    lines[3].1 = TextStyle::Selected;
    let mut output = Vec::new();
    screen.draw_to(&mut output, &lines, 1, 3).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert_eq!(output.matches('\n').count(), 1);
    assert!(output.contains("/help"));
    assert!(output.contains("/model"));
    assert!(!output.contains("> /"));
}

#[test]
fn copy_feedback_updates_only_input_and_footer_without_erasing_the_frame() {
    let mut screen = Screen::pinned();
    let mut lines = vec![
        (String::new(), TextStyle::Plain),
        ("─".repeat(79), TextStyle::Border),
        ("❯ /copy-session-id".into(), TextStyle::Plain),
        ("─".repeat(79), TextStyle::Border),
        ("ask permissions on".into(), TextStyle::Muted),
    ];
    screen
        .draw_pinned_to(&mut Vec::new(), &lines, 2, 18, 32, 4)
        .unwrap();
    let anchor = screen.top;
    lines[2].0 = "❯ ".into();
    lines[4].0 = "Copied session ID to clipboard: fixture".into();
    let mut bytes = Vec::new();
    screen
        .draw_pinned_to(&mut bytes, &lines, 2, 2, 32, 29)
        .unwrap();
    let output = String::from_utf8(bytes).unwrap();
    assert_eq!(screen.top, anchor);
    assert!(output.contains("Copied session ID"));
    assert_eq!(output.matches("\x1b[K").count(), 2);
    for forbidden in ["\x1b[J", "\x1b[2J", "\x1b[3J", "\x1b[?2004l", "\n", "─"] {
        assert!(!output.contains(forbidden), "{output:?}");
    }
}

#[test]
fn resize_invalidates_rows_including_old_menu_tail() {
    let mut screen = Screen::default();
    let lines = frame_lines();
    screen.draw_to(&mut Vec::new(), &lines, 1, 3).unwrap();
    screen.invalidated = true;
    let mut output = Vec::new();
    screen.draw_to(&mut output, &lines[..2], 1, 3).unwrap();
    let output = String::from_utf8(output).unwrap();
    assert_eq!(output.matches("\x1b[K").count(), 4);
    assert!(!output.contains('\n'));
}

#[test]
fn handoff_anchor_survives_an_unrelated_cursor_move_and_notices_are_recorded() {
    let mut screen = Screen::pinned();
    screen.top = Some(20);
    screen
        .draw_pinned_to(&mut Vec::new(), &frame_lines(), 1, 3, 36, 0)
        .unwrap();
    assert_eq!(screen.transcript_end, Some(20));
    let mut history = crate::terminal::scrollback::Scrollback::default();
    history.push("Previous answer".into(), None);
    let mut output = Vec::new();
    write_notice(
        &mut output,
        &mut history,
        "Agent sender · queued\n中文 body\nsecond line",
        80,
    )
    .unwrap();
    assert_eq!(
        history.all().join("\r\n") + "\r\n",
        "Previous answer\r\n".to_owned() + &String::from_utf8(output).unwrap()
    );
}

#[test]
fn submit_handoff_keeps_bottom_box_in_place_without_clear_down() {
    let mut terminal = vt100::Parser::new(24, 80, 100);
    terminal.process(b"WELCOME\r\nworkspace\r\n");
    let mut history = crate::terminal::scrollback::Scrollback::default();
    history.set_welcome("WELCOME\nworkspace\n".into());
    let width = 79;
    let rule = "\u{2500}".repeat(width);
    let footer = ("Ask · high".to_owned(), TextStyle::Muted);
    // Idle frame with a Tip above the input box (matching the live turn bottom 4 rows).
    let idle_lines = vec![
        (
            "  \u{23bf}  Tip: Type / to browse available commands.".to_owned(),
            TextStyle::Muted,
        ),
        (String::new(), TextStyle::Plain),
        (rule.clone(), TextStyle::Border),
        ("❯ hello".to_owned(), TextStyle::Plain),
        (rule.clone(), TextStyle::Border),
        footer.clone(),
    ];
    let mut screen = Screen::pinned();
    let mut draw_out = Vec::new();
    screen
        .draw_pinned_to(&mut draw_out, &idle_lines, 3, 7, 24, 2)
        .unwrap();
    terminal.process(&draw_out);
    let before: Vec<_> = terminal.screen().rows(0, 80).collect();
    assert_eq!(before[18], "  \u{23bf}  Tip: Type / to browse available commands.");
    assert_eq!(before[20], rule);
    assert_eq!(before[21], "❯ hello");
    assert_eq!(before[22], rule);
    assert_eq!(before[23], "Ask · high");

    let mut finish_out = Vec::new();
    let handoff_row = screen
        .finish_handoff_to(
            &mut finish_out,
            "hello",
            "❯ ",
            std::slice::from_ref(&footer),
            width,
            80,
            24,
            &mut history,
        )
        .unwrap();
    let emitted = String::from_utf8(finish_out.clone()).unwrap();
    assert!(
        !emitted.contains("\x1b[J"),
        "submitting with free rows must not emit ED(0) clear-down: {emitted:?}"
    );
    terminal.process(&finish_out);
    let after: Vec<_> = terminal.screen().rows(0, 80).collect();
    assert_eq!(after[0], "WELCOME");
    assert_eq!(after[1], "workspace");
    assert!(
        after[2..10].iter().any(|row| row.contains("hello")),
        "submitted prompt should appear below banner: {:?}",
        &after[..12]
    );
    assert_eq!(after[18], "", "old tip row above box should be cleared");
    assert_eq!(after[20], before[20], "top border row must not move");
    assert_eq!(after[21].trim_end(), "❯");
    assert_eq!(after[22], before[22], "bottom border row must not move");
    assert_eq!(after[23], before[23], "footer row must not move");
    assert!(handoff_row.is_some_and(|row| row >= 5 && row <= 20));
}

#[test]
fn submit_handoff_scrolls_full_screen_without_putting_old_box_into_scrollback() {
    let mut terminal = vt100::Parser::new(12, 60, 100);
    for index in 0..8 {
        terminal.process(format!("history {index}\r\n").as_bytes());
    }
    let mut history = crate::terminal::scrollback::Scrollback::default();
    let width = 59;
    let rule = "\u{2500}".repeat(width);
    let footer = ("Ask".to_owned(), TextStyle::Muted);
    let idle_lines = vec![
        (rule.clone(), TextStyle::Border),
        ("❯ submitted question".to_owned(), TextStyle::Plain),
        (rule.clone(), TextStyle::Border),
        footer.clone(),
    ];
    let mut screen = Screen::pinned();
    let mut draw_out = Vec::new();
    screen
        .draw_pinned_to(&mut draw_out, &idle_lines, 1, 10, 12, 8)
        .unwrap();
    terminal.process(&draw_out);

    let mut finish_out = Vec::new();
    let handoff_row = screen
        .finish_handoff_to(
            &mut finish_out,
            "submitted question",
            "❯ ",
            std::slice::from_ref(&footer),
            width,
            60,
            12,
            &mut history,
        )
        .unwrap();
    terminal.process(&finish_out);
    let after: Vec<_> = terminal.screen().rows(0, 60).collect();
    assert_eq!(handoff_row, Some(8));
    assert_eq!(after[8], rule);
    assert_eq!(after[9].trim_end(), "❯");
    assert_eq!(after[10], rule);
    assert_eq!(after[11], "Ask");
    assert!(
        after[..8].iter().any(|row| row.contains("submitted question")),
        "submitted prompt must be visible above bottom box: {after:?}"
    );
    assert!(
        !after[..8].iter().any(|row| row == "Ask"),
        "old footer must not scroll into transcript: {after:?}"
    );
}

/// Feeds `output` one byte at a time, as a slow link may deliver it, and
/// fails if the input box or the footer is ever missing from the bottom.
fn assert_box_never_missing(terminal: &mut vt100::Parser, output: &[u8], footer: &str) {
    let (rows, cols) = terminal.screen().size();
    for (index, byte) in output.iter().enumerate() {
        terminal.process(&[*byte]);
        let shown: Vec<_> = terminal.screen().rows(0, cols).collect();
        let bottom = &shown[(rows as usize).saturating_sub(6)..];
        assert!(
            bottom.iter().any(|row| row.starts_with('\u{276f}'))
                && bottom.iter().any(|row| row == footer),
            "input box or footer missing after byte {index}: {shown:?}"
        );
    }
}

#[test]
fn the_idle_prompt_takes_over_a_finished_turns_box_without_blanking_it() {
    let mut terminal = vt100::Parser::new(24, 80, 100);
    let rule = "\u{2500}".repeat(79);
    terminal.process("WELCOME\r\n\u{25cf} answer\r\n".as_bytes());
    terminal.process(
        format!("\x1b[21;1H{rule}\x1b[22;1H\u{276f} \x1b[23;1H{rule}\x1b[24;1HAsk").as_bytes(),
    );
    let lines = vec![
        (String::new(), TextStyle::Plain),
        (rule.clone(), TextStyle::Border),
        ("\u{276f} ".to_owned(), TextStyle::Plain),
        (rule.clone(), TextStyle::Border),
        ("Ask".to_owned(), TextStyle::Muted),
    ];
    let mut screen = Screen::pinned();
    // The row the finished turn handed off, as `take_handoff` returns it.
    screen.top = Some(19);
    let mut out = Vec::new();
    screen.draw_pinned_to(&mut out, &lines, 2, 2, 24, 0).unwrap();
    assert!(!String::from_utf8_lossy(&out).contains("\x1b[J"));
    assert_box_never_missing(&mut terminal, &out, "Ask");
    let after: Vec<_> = terminal.screen().rows(0, 80).collect();
    assert_eq!(after[1], "\u{25cf} answer");
    assert_eq!(after[23], "Ask");
}

#[test]
fn a_submit_that_scrolls_keeps_the_box_on_screen_throughout() {
    let mut terminal = vt100::Parser::new(12, 60, 100);
    for index in 0..8 {
        terminal.process(format!("history {index}\r\n").as_bytes());
    }
    let mut history = crate::terminal::scrollback::Scrollback::default();
    let rule = "\u{2500}".repeat(59);
    let footer = ("Ask".to_owned(), TextStyle::Muted);
    let idle_lines = vec![
        (rule.clone(), TextStyle::Border),
        ("\u{276f} a longer question".to_owned(), TextStyle::Plain),
        (rule.clone(), TextStyle::Border),
        footer.clone(),
    ];
    let mut screen = Screen::pinned();
    let mut draw_out = Vec::new();
    screen.draw_pinned_to(&mut draw_out, &idle_lines, 1, 10, 12, 8).unwrap();
    terminal.process(&draw_out);
    let mut finish_out = Vec::new();
    screen
        .finish_handoff_to(
            &mut finish_out,
            "a longer question\nover two lines",
            "\u{276f} ",
            std::slice::from_ref(&footer),
            59,
            60,
            12,
            &mut history,
        )
        .unwrap();
    assert!(!String::from_utf8_lossy(&finish_out).contains("\x1b[J"));
    assert_box_never_missing(&mut terminal, &finish_out, "Ask");
    let after: Vec<_> = terminal.screen().rows(0, 60).collect();
    assert!(after.iter().any(|row| row.contains("over two lines")), "{after:?}");
    assert_eq!(after[11], "Ask");
}

#[test]
fn idle_tip_above_input_keeps_bottom_composer_aligned_with_plain_layout() {
    let mut plain_term = vt100::Parser::new(24, 60, 100);
    let mut tip_term = vt100::Parser::new(24, 60, 100);
    let rule = "\u{2500}".repeat(59);
    let plain_lines = vec![
        (String::new(), TextStyle::Plain),
        (rule.clone(), TextStyle::Border),
        ("❯ ".to_owned(), TextStyle::Plain),
        (rule.clone(), TextStyle::Border),
        ("Ask".to_owned(), TextStyle::Muted),
    ];
    let tip_lines = vec![
        (
            "Ctrl+O details · PgUp/PgDn scroll".to_owned(),
            TextStyle::Muted,
        ),
        (
            "  \u{23bf}  Tip: Type / to browse available commands.".to_owned(),
            TextStyle::Muted,
        ),
        (String::new(), TextStyle::Plain),
        (rule.clone(), TextStyle::Border),
        ("❯ ".to_owned(), TextStyle::Plain),
        (rule.clone(), TextStyle::Border),
        ("Ask".to_owned(), TextStyle::Muted),
    ];
    let mut plain_screen = Screen::pinned();
    let mut plain_out = Vec::new();
    plain_screen
        .draw_pinned_to(&mut plain_out, &plain_lines, 2, 2, 24, 3)
        .unwrap();
    plain_term.process(&plain_out);

    let mut tip_screen = Screen::pinned();
    let mut tip_out = Vec::new();
    tip_screen
        .draw_pinned_to(&mut tip_out, &tip_lines, 4, 2, 24, 3)
        .unwrap();
    tip_term.process(&tip_out);

    let plain_rows: Vec<_> = plain_term.screen().rows(0, 60).collect();
    let tip_rows: Vec<_> = tip_term.screen().rows(0, 60).collect();
    for row in 20..24 {
        assert_eq!(
            plain_rows[row], tip_rows[row],
            "bottom composer row {row} shifted when tip/details hints were shown"
        );
    }
}

#[test]
fn completed_first_turn_keeps_welcome_above_idle_composer() {
    let mut terminal = vt100::Parser::new(30, 80, 100);
    terminal.process(b"WELCOME\r\nMODEL\r\nWORKSPACE\r\n\r\n");
    let mut history = crate::terminal::scrollback::Scrollback::default();
    history.set_welcome("WELCOME\nMODEL\nWORKSPACE\n\n".into());
    for row in history.record_prompt("FIRST") {
        terminal.process(format!("{row}\r\n").as_bytes());
    }
    for row in history.push_flow("Connection failed", "", "", 79) {
        terminal.process(format!("{row}\r\n").as_bytes());
    }
    let cursor = terminal.screen().cursor_position().0 as usize;
    let mut screen = Screen::pinned();
    screen.align_transcript = !history.has_welcome();
    let mut output = Vec::new();
    screen
        .draw_pinned_to(&mut output, &frame_lines(), 1, 3, 30, cursor)
        .unwrap();
    terminal.process(&output);
    history.update_welcome(screen.transcript_end.unwrap());
    assert!(history.has_welcome());
    let rows: Vec<_> = terminal.screen().rows(0, 80).collect();
    assert_eq!(&rows[..3], &["WELCOME", "MODEL", "WORKSPACE"]);
    assert_eq!(screen.transcript_end, Some(cursor));
    assert_eq!(screen.top, Some(26));
}

#[test]
fn command_selection_anchors_to_output_before_bottom_padding() {
    let mut screen = Screen::pinned();
    screen.align_transcript = false;
    screen
        .draw_pinned_to(&mut Vec::new(), &frame_lines(), 1, 3, 36, 20)
        .unwrap();
    let mut history = crate::terminal::scrollback::Scrollback::default();
    history.push("Python".into(), None);
    history.push("TypeScript".into(), None);
    let snapshot = history.screen(screen.transcript_end.unwrap() as u16, 36);
    assert_eq!(snapshot[18], "Python");
    assert_eq!(snapshot[19], "TypeScript");
    assert!(snapshot[20..].iter().all(String::is_empty));
    assert_ne!(screen.top.map(usize::from), screen.transcript_end);
}

#[test]
fn submission_anchor_excludes_bottom_padding_and_tracks_scrolling() {
    let mut screen = Screen::pinned();
    screen.align_transcript = true;
    let lines = frame_lines();
    screen
        .draw_pinned_to(&mut Vec::new(), &lines, 1, 3, 30, 2)
        .unwrap();
    assert_eq!(screen.transcript_end, Some(26));
    screen
        .draw_pinned_to(&mut Vec::new(), &lines, 1, 4, 30, 27)
        .unwrap();
    assert_eq!(screen.transcript_end, Some(26));
    let mut screen = Screen::pinned();
    screen
        .draw_pinned_to(&mut Vec::new(), &lines, 1, 3, 10, 9)
        .unwrap();
    assert_eq!(screen.transcript_end, Some(6));
}

#[test]
fn completion_has_one_blank_row_before_bottom_composer() {
    let mut terminal = vt100::Parser::new(12, 40, 100);
    terminal.process(b"reply\r\ncompleted\r\n");
    let mut lines = vec![(String::new(), TextStyle::Plain)];
    lines.extend(frame_lines());
    let mut screen = Screen::pinned();
    screen.align_transcript = true;
    let mut output = Vec::new();
    screen
        .draw_pinned_to(&mut output, &lines, 2, 3, 12, 2)
        .unwrap();
    terminal.process(&output);
    let rows: Vec<_> = terminal.screen().rows(0, 40).collect();
    assert_eq!(rows[5], "reply");
    assert_eq!(rows[6], "completed");
    assert_eq!(rows[7], "");
    assert_eq!(rows[8], lines[1].0);
    assert_eq!(rows[11], lines[4].0);
    output.clear();
    screen
        .draw_pinned_to(&mut output, &lines, 2, 4, 12, 9)
        .unwrap();
    terminal.process(&output);
    assert_eq!(terminal.screen().rows(0, 40).collect::<Vec<_>>(), rows);
}

#[test]
fn composer_stays_at_bottom_with_short_transcript_adjacent() {
    let mut screen = Screen::pinned();
    screen.align_transcript = true;
    let lines = frame_lines();
    let mut output = Vec::new();
    // Move the short transcript down into the otherwise unused tail rows.
    screen
        .draw_pinned_to(&mut output, &lines, 1, 3, 10, 2)
        .unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(
        output.contains("\x1b[4T"),
        "transcript follows the composer into unused rows"
    );
    assert!(
        output.contains("\x1b[7;1H"),
        "first line is pinned above the footer"
    );
    assert!(output.contains("\x1b[10;1H"), "footer occupies bottom row");
    assert!(output.ends_with("\x1b[8;4H"), "cursor on the input row");
    assert!(
        !output.contains("\r\n"),
        "nothing scrolls when it already fits"
    );
    assert_eq!(screen.top, Some(6));
}

#[test]
fn startup_banner_and_slash_menu_remain_stable() {
    let mut terminal = vt100::Parser::new(24, 80, 100);
    terminal.process(b"DeepSeek Code\r\nworkspace\r\n");
    let mut screen = Screen::pinned();
    let lines = frame_lines();
    let mut output = Vec::new();
    screen
        .draw_pinned_to(&mut output, &lines, 1, 3, 24, 2)
        .unwrap();
    terminal.process(&output);
    assert_eq!(
        terminal.screen().rows(0, 80).next().unwrap(),
        "DeepSeek Code"
    );
    let original: Vec<_> = terminal.screen().rows(0, 80).collect();
    let mut overlay = CommandOverlay::default();
    let menu = vec![
        ("/add-dir".into(), TextStyle::Selected),
        ("/agents".into(), TextStyle::Muted),
    ];
    for bottom in [20, 19, 20] {
        output.clear();
        overlay
            .draw_to(&mut output, &menu, bottom, &original)
            .unwrap();
        terminal.process(&output);
        assert_eq!(terminal.screen().contents().matches("/add-dir").count(), 1);
        output.clear();
        overlay.draw_to(&mut output, &[], 0, &[]).unwrap();
        terminal.process(&output);
        assert_eq!(terminal.screen().rows(0, 80).collect::<Vec<_>>(), original);
    }
    assert_eq!(screen.transcript_end, Some(2));
}

#[test]
fn growing_pinned_prompt_scrolls_only_the_rows_it_overshoots() {
    let mut screen = Screen::pinned();
    let mut lines = frame_lines();
    screen
        .draw_pinned_to(&mut Vec::new(), &lines, 1, 3, 10, 9)
        .unwrap();
    lines.push(("/status".into(), TextStyle::Muted));
    let mut output = Vec::new();
    screen
        .draw_pinned_to(&mut output, &lines, 1, 3, 10, 9)
        .unwrap();
    let output = String::from_utf8(output).unwrap();
    assert_eq!(output.matches("\r\n").count(), 1);
    assert!(output.starts_with("\x1b[10;1H\r\n"));
    assert!(
        output.contains("\x1b[6;1H"),
        "the taller frame starts a row up"
    );
    assert_eq!(screen.top, Some(5));
}

#[test]
fn shrinking_pinned_prompt_erases_the_rows_it_leaves() {
    let mut screen = Screen::pinned();
    let mut terminal = vt100::Parser::new(10, 40, 0);
    let mut lines = frame_lines();
    let mut first = Vec::new();
    screen.draw_pinned_to(&mut first, &lines, 1, 3, 10, 9).unwrap();
    terminal.process(&first);
    let before: Vec<String> = terminal.screen().rows(0, 40).collect();
    lines.pop();
    let mut output = Vec::new();
    screen
        .draw_pinned_to(&mut output, &lines, 1, 3, 10, 9)
        .unwrap();
    terminal.process(&output);
    let output = String::from_utf8(output).unwrap();
    // Rows are cleared one at a time: an erase to the end of the screen
    // would show the box missing until the new frame arrives.
    assert!(!output.contains("\x1b[J"), "{output:?}");
    assert!(!output.contains("\r\n"), "the transcript does not move");
    let after: Vec<String> = terminal.screen().rows(0, 40).collect();
    assert_eq!(after[..6], before[..6], "the transcript stays");
    assert_eq!(after[6], "", "the row the frame left is erased");
    assert_eq!(
        after[7..].iter().map(|row| row.trim_end()).collect::<Vec<_>>(),
        lines.iter().map(|(text, _)| text.trim_end()).collect::<Vec<_>>()
    );
    assert_eq!(screen.top, Some(7));
}

#[test]
fn tiny_pinned_prompt_keeps_input_and_cursor_visible() {
    let lines = vec![
        ("top border".into(), TextStyle::Border),
        ("INPUT_SENTINEL".into(), TextStyle::Plain),
        ("bottom border".into(), TextStyle::Border),
        ("footer".into(), TextStyle::Muted),
    ];
    for rows in 1..=3 {
        let mut screen = Screen::pinned();
        let mut output = Vec::new();
        screen
            .draw_pinned_to(&mut output, &lines, 1, 4, rows, 0)
            .unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("INPUT_SENTINEL"));
        let input_row = if rows == 1 { 1 } else { 2 };
        assert!(output.ends_with(&format!("\x1b[{input_row};5H")));
    }
}

#[test]
fn pinned_prompt_taller_than_the_screen_keeps_its_bottom_rows() {
    let mut screen = Screen::pinned();
    let lines = vec![("row".into(), TextStyle::Plain); 12];
    let mut output = Vec::new();
    screen
        .draw_pinned_to(&mut output, &lines, 11, 0, 10, 9)
        .unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("\x1b[1;1H"), "the frame fills the screen");
    assert!(
        !output.contains("\x1b[11;1H"),
        "rows past the screen are dropped"
    );
    assert!(output.ends_with("\x1b[10;1H"));
    assert_eq!(screen.top, Some(0));
}

#[test]
fn related_description_matches_follow_exact_model_and_menu_keeps_selection_visible() {
    let commands = vec![
        ("/status".into(), "Inspect model state".into()),
        ("/model".into(), "Change model".into()),
        ("/model-test".into(), "Test".into()),
        ("/exit".into(), "Exit".into()),
    ];
    assert_eq!(matches(&commands, "/model"), vec![1, 2, 0]);
    // The reference order for `/co` and `/mo`: shortest prefix matches
    // first, then names containing the text, then letters in order.
    let names = [
        "/compact",
        "/context",
        "/config",
        "/color",
        "/copy",
        "/model",
        "/memory",
        "/auto-mode-setup",
    ];
    let commands: Vec<(String, String)> = names
        .iter()
        .map(|name| (name.to_string(), String::new()))
        .collect();
    let order = |text| {
        matches(&commands, text)
            .into_iter()
            .map(|index| names[index])
            .collect::<Vec<_>>()
    };
    assert_eq!(
        order("/co"),
        ["/copy", "/color", "/config", "/compact", "/context"]
    );
    assert_eq!(
        order("/mo"),
        ["/model", "/auto-mode-setup", "/memory"]
    );
    assert_eq!(order("/")[..3], ["/auto-mode-setup", "/color", "/compact"]);
    // Scattered letters elsewhere in a long name are no match.
    let skill = vec![("/synced:54534282-ab-x9x".to_string(), String::new())];
    assert!(matches(&skill, "/xx").is_empty());
    assert_eq!(menu_page(&[1, 3, 1, 2, 1], 1, 4), (0, 2));
    assert_eq!(menu_page(&[1, 3, 1, 2, 1], 3, 4), (2, 5));
    assert_eq!(menu_page(&[3], 0, 0), (0, 0));
}
#[test]
fn collapsed_details_are_hidden_and_expanded_details_keep_collapse_target() {
    let mut details = DetailsPanel {
        entries: vec![(
            "Read src/main.rs".into(),
            "one\ntwo\nthree\nfour\nfive\nsix".into(),
        )],
        ..Default::default()
    };
    let collapsed = details.render(80, 5);
    assert!(collapsed.lines.is_empty());
    assert!(collapsed.toggle.is_none());
    details.toggle();
    let expanded = details.render(80, 5);
    assert_eq!(expanded.lines.len(), 5);
    assert_eq!(expanded.viewport, 3);
    assert_eq!(expanded.toggle.unwrap().row, 4);
    assert!(expanded.lines.last().unwrap().0.starts_with("Show less"));
    details.toggle();
    assert!(details.render(80, 5).lines.is_empty());
}
#[test]
fn detail_scroll_clamps_and_resize_reflows_full_output() {
    let mut details = DetailsPanel {
        entries: vec![(
            "Read".into(),
            "\u{4e2d}\u{6587}abcdef\nsecond\nthird\nfourth".into(),
        )],
        expanded: true,
        ..Default::default()
    };
    let frame = details.render(5, 4);
    assert_eq!(frame.viewport, 2);
    assert!(details
        .wrapped
        .iter()
        .any(|line| line == "\u{4e2d}\u{6587}a"));
    details.scroll_by(1, frame.viewport);
    assert_eq!(details.scroll, 1);
    details.scroll_by(-1, frame.viewport);
    assert_eq!(details.scroll, 0);
    details.scroll_by(100, frame.viewport);
    assert_eq!(details.scroll, details.wrapped.len() - frame.viewport);
    details.scroll_by(-100, frame.viewport);
    assert_eq!(details.scroll, 0);
    let narrow_len = details.wrapped.len();
    details.render(80, 4);
    assert!(details.wrapped.len() < narrow_len);
    assert!(details
        .wrapped
        .iter()
        .any(|line| line == "\u{4e2d}\u{6587}abcdef"));
}
#[test]
fn details_strip_terminal_controls_but_preserve_newlines_and_tabs() {
    let lines = wrap_detail("ok\u{1b}[2J\r\n\t\u{4e2d}\u{6587}\u{009b}", 80);
    assert_eq!(lines, ["ok[2J", "    \u{4e2d}\u{6587}"]);
    assert!(lines.iter().all(|line| !line.chars().any(char::is_control)));
}
#[test]
fn empty_or_short_terminal_details_do_not_overflow_budget() {
    assert!(DetailsPanel::default().render(80, 4).lines.is_empty());
    let mut panel = DetailsPanel {
        entries: vec![("Read".into(), "output".into())],
        expanded: true,
        ..Default::default()
    };
    assert!(panel.render(80, 0).lines.is_empty());
    assert!(panel.render(80, 2).lines.is_empty());
}
#[test]
fn pasted_unicode_is_editable_and_control_codes_are_removed() {
    let mut b = InputText::default();
    b.insert("中🙂\r\ntext\u{1b}");
    assert_eq!(b.text(), "中🙂\ntext");
    b.cursor = 1;
    b.insert("文");
    assert_eq!(b.text(), "中文🙂\ntext");
}
#[test]
fn refresh_subcommands_complete_and_replace_the_typed_word() {
    let names = |text: &str, ids: &[String]| {
        argument_matches(text, ids)
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names("/model r", &[]), ["/model refresh"]);
    assert_eq!(names("/provider r", &[]), ["/provider refresh"]);
    assert_eq!(
        names("/provider ", &[]),
        ["/provider add", "/provider edit", "/provider list", "/provider refresh"]
    );
    let providers = vec!["alpha".to_owned(), "beta".to_owned()];
    assert_eq!(
        names("/provider refresh ", &providers),
        ["/provider refresh alpha", "/provider refresh beta"]
    );
    assert_eq!(
        names("/provider refresh b", &providers),
        ["/provider refresh beta"]
    );
    assert!(names("/model refresh ", &providers).is_empty());
    assert!(names("/help arg", &providers).is_empty());
    assert!(names("/provider refresh beta extra", &providers).is_empty());
    // Accepting a candidate puts the whole command line in the prompt.
    let candidate = argument_matches("/model r", &[]).remove(0).0;
    assert_eq!(format!("{candidate} "), "/model refresh ");
}

#[test]
fn filters_builtins_and_dynamic_commands_without_matching_arguments() {
    let c = vec![
        ("/help".into(), "Help".into()),
        ("/skill:review".into(), "Review".into()),
    ];
    assert_eq!(matches(&c, "/"), vec![0, 1]);
    assert_eq!(matches(&c, "/skill"), vec![1]);
    assert!(matches(&c, "/help arg").is_empty());
    let unsorted = vec![
        ("/worktree".into(), "Worktrees".into()),
        ("/compact".into(), "Compact".into()),
        ("/add-dir".into(), "Add a directory to compact".into()),
        ("/color".into(), "Color".into()),
    ];
    assert_eq!(matches(&unsorted, "/"), vec![2, 3, 1, 0]);
    // Name prefixes first, then substring and description matches, each alphabetical.
    assert_eq!(matches(&unsorted, "/co"), vec![3, 1, 2]);
}
#[test]
fn display_width_handles_wide_and_combining_characters() {
    assert_eq!(clipped("中文abc", 5), "中文a");
    assert_eq!(clipped("e\u{301}x", 1), "e\u{301}");
    assert_eq!(clipped("\u{1b}hi", 2), "hi");
}

/// The idle panel consumes the callback's background count and rows
/// separately: foreground children show up without marking the title.
#[test]
fn idle_panel_title_uses_background_count_and_rows_fill_the_panel() {
    fn agent(session: &str, description: &str) -> crate::background_commands::Agent {
        crate::background_commands::Agent {
            address: crate::background_commands::HistoryAddress {
                session: session.into(),
                store: String::new(),
                incarnation: String::new(),
            },
            agent_type: "general".into(),
            description: description.into(),
            started_ms: 0,
            output_tokens: 0,
            tokens_estimated: false,
        }
    }

    let mut editor = PromptEditor::default();
    // A detached turn's foreground child is a panel row, not background work.
    editor.set_agent_rows(Box::new(|| (0, vec![agent("child-b", "foreground B")])));
    let (background, records, lines) = editor.poll_agent_rows(80).unwrap();
    assert!(!background, "a foreground child must not mark the title busy");
    assert!(!crate::terminal::title::background_active());
    assert_eq!(records.len(), 1);
    let panel = lines.join("\n");
    assert!(panel.contains("foreground B"), "{panel}");

    // One background job plus the foreground child: both rows show and the
    // background count alone sets the title marker.
    editor.set_agent_rows(Box::new(|| {
        (
            1,
            vec![
                agent("child-a", "background A"),
                agent("child-b", "foreground B"),
            ],
        )
    }));
    let (background, records, lines) = editor.poll_agent_rows(80).unwrap();
    assert!(background, "a background job must mark the title busy");
    assert!(crate::terminal::title::background_active());
    assert_eq!(records.len(), 2);
    let panel = lines.join("\n");
    assert!(panel.contains("background A"), "{panel}");
    assert!(panel.contains("foreground B"), "{panel}");
    crate::terminal::title::background(false);
}

#[test]
fn set_history_replaces_prior_session_prompts_on_switch() {
    let mut editor = PromptEditor::default();
    editor.set_history(vec!["session-a-1".into(), "session-a-2".into()]);
    assert_eq!(editor.history, vec!["session-a-1", "session-a-2"]);

    editor.set_history(Vec::new());
    assert!(editor.history.is_empty());

    editor.set_history(vec!["session-b-1".into()]);
    assert_eq!(editor.history, vec!["session-b-1"]);
}
