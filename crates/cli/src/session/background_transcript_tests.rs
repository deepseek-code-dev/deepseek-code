use super::*;

#[test]
fn interruption_settles_only_unreported_calls_after_draining_results() {
    let mut live = BackgroundTranscript::default();
    let mut tools: Vec<_> = ["Bash", "Write", "Read", "ApplyPatch"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| message_repo::ToolCallRow {
            id: format!("inv-{index}"),
            message_id: String::new(),
            name: name.into(),
            input: Some("{}".into()),
            output: None,
            is_error: false,
            sort_order: index as i64,
        })
        .collect();
    tools[1].output = Some(String::new()); // Empty is still a real success.
    tools[2].output = Some("Permission denied".into());
    tools[2].is_error = true;
    // A completion already in the event queue wins over the fallback.
    live.observe(
        &EngineEvent::ToolUseDone {
            tool_use_id: "inv-3".into(),
            tool_name: "ApplyPatch".into(),
            tool_input: json!({"patch":"reviewed input"}),
            output: "Actual completed result".into(),
            is_error: false,
        },
        &mut tools,
    );
    let completed = serde_json::to_value(&tools[1..]).unwrap();
    live.dirty = false;
    live.finish_interrupted(&mut tools);
    assert!(live.dirty);
    assert_eq!(tools[0].id, "inv-0");
    assert_eq!(tools[0].input.as_deref(), Some("{}"));
    assert_eq!(
        tools[0].output.as_deref(),
        Some(message_repo::UNFINISHED_TOOL_RESULT)
    );
    assert!(tools[0].is_error);
    assert_eq!(serde_json::to_value(&tools[1..]).unwrap(), completed);
    let settled = serde_json::to_value(&tools).unwrap();
    live.dirty = false;
    live.finish_interrupted(&mut tools);
    assert!(!live.dirty);
    assert_eq!(serde_json::to_value(&tools).unwrap(), settled);
}

#[test]
fn worker_snapshot_retains_full_text_thinking_and_updates_one_tool() {
    let temp = tempfile::tempdir().unwrap();
    let stores=Arc::new(RuntimePaths::new(temp.path().to_owned()).unwrap().open_stores().unwrap());
    let store=deepseek_code_core::runtime::SessionStore::new(stores.clone());
    let session = store.create(temp.path(), "fixture", "fixture").unwrap();
    let assistant = store.append(&session, "assistant", "").unwrap();
    let shard = stores.open_session(&session).unwrap();
    let history = ExecutorHistory::Session(shard.clone());
    let mut live = BackgroundTranscript::default();
    let mut tools = Vec::new();
    let text = "full text ".repeat(2000);
    live.observe(&EngineEvent::Text(text.clone()), &mut tools);
    live.observe(
        &EngineEvent::ToolArgDelta {
            tool_use_id: "call".into(),
            delta: "{\"path\":".into(),
        },
        &mut tools,
    );
    live.flush(&history,
        &assistant,
        &text,
        "private reasoning",
        &tools,
    )
    .unwrap();
    shard.read(|r| {
            let message=r.messages()?.into_iter().find(|m|m.id==assistant).unwrap();
            assert_eq!(message.content, text);
            assert_eq!(message.thinking.as_deref(),Some("private reasoning"));
            let calls = r.tools(&assistant)?;
            assert_eq!(calls[0].input.as_deref(), Some("{\"path\":"));
            Ok(())
        })
        .unwrap();
    let done = EngineEvent::ToolUseDone {
        tool_use_id: "call".into(),
        tool_name: "Read".into(),
        tool_input: json!({"path":"file"}),
        output: "complete".into(),
        is_error: false,
    };
    live.observe(
        &EngineEvent::ToolBodyDuration {
            tool_use_id: "call".into(),
            started_at_ms: 5,
            duration_ms: 7,
        },
        &mut tools,
    );
    live.observe(&done, &mut tools);
    live.observe(&done, &mut tools);
    live.flush(&history,
        &assistant,
        &text,
        "private reasoning",
        &tools,
    )
    .unwrap();
    assert!(!live.dirty);
    shard.read(|r| {
            let calls = r.tools(&assistant)?;
            // Stored with the result: a killed worker never reaches turn end.
            assert_eq!(r.tool_duration(&format!("{assistant}:call"))?, Some(7));
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].id, format!("{assistant}:call"));
            assert_eq!(calls[0].output.as_deref(), Some("complete"));
            Ok(())
        })
        .unwrap();
}

#[test]
fn five_occurrences_persist_five_rows_and_a_mirror_updates_one() {
    let temp = tempfile::tempdir().unwrap();
    let stores=Arc::new(RuntimePaths::new(temp.path().to_owned()).unwrap().open_stores().unwrap());
    let store=deepseek_code_core::runtime::SessionStore::new(stores.clone());
    let session = store.create(temp.path(), "fixture", "fixture").unwrap();
    let assistant = store.append(&session, "assistant", "").unwrap();
    let shard = stores.open_session(&session).unwrap();
    let history = ExecutorHistory::Session(shard.clone());
    let mut live = BackgroundTranscript::default();
    let mut tools = Vec::new();
    for index in 0..5 {
        let (name, input) = if index < 3 {
            (
                "Bash",
                json!({"command":format!("printf 'RESULT_{index}'")}),
            )
        } else {
            ("Read", json!({"file_path":format!("file-{index}.txt")}))
        };
        live.observe(
            &EngineEvent::ToolUseDone {
                tool_use_id: format!("inv-scope-{index}"),
                tool_name: name.into(),
                tool_input: input,
                output: format!("OUT_{index}"),
                is_error: false,
            },
            &mut tools,
        );
    }
    // A mirrored completion of the same occurrence is not a new execution.
    live.observe(
        &EngineEvent::ToolUseDone {
            tool_use_id: "inv-scope-0".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command":"printf 'RESULT_0'"}),
            output: "OUT_0".into(),
            is_error: false,
        },
        &mut tools,
    );
    // A changed completion updates its own row without adding one.
    live.observe(
        &EngineEvent::ToolUseDone {
            tool_use_id: "inv-scope-1".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command":"printf 'RESULT_1'"}),
            output: "UPDATED_1".into(),
            is_error: false,
        },
        &mut tools,
    );
    live.flush(&history, &assistant, "", "", &tools)
        .unwrap();
    shard.read(|r| {
            let calls = r.tools(&assistant)?;
            assert_eq!(calls.len(), 5);
            assert_eq!(
                calls[0].input.as_deref(),
                Some(r#"{"command":"printf 'RESULT_0'"}"#)
            );
            assert_eq!(calls[1].output.as_deref(), Some("UPDATED_1"));
            assert_eq!(
                calls[3].input.as_deref(),
                Some(r#"{"file_path":"file-3.txt"}"#)
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn legacy_missing_input_completion_keeps_the_start_input() {
    let temp = tempfile::tempdir().unwrap();
    let stores=Arc::new(RuntimePaths::new(temp.path().to_owned()).unwrap().open_stores().unwrap());
    let store=deepseek_code_core::runtime::SessionStore::new(stores.clone());
    let session = store.create(temp.path(), "fixture", "fixture").unwrap();
    let assistant = store.append(&session, "assistant", "").unwrap();
    let shard = stores.open_session(&session).unwrap();
    let history = ExecutorHistory::Session(shard.clone());
    let mut live = BackgroundTranscript::default();
    let mut tools = Vec::new();
    live.observe(
        &EngineEvent::ToolUseStart {
            tool_use_id: "inv-scope-1".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command":"printf 'RICH_INPUT'"}),
            text_before: String::new(),
            display_title: None,
        },
        &mut tools,
    );
    live.observe(
        &EngineEvent::ToolUseDone {
            tool_use_id: "inv-scope-1".into(),
            tool_name: "Bash".into(),
            tool_input: json!({}),
            output: "RICH_INPUT".into(),
            is_error: false,
        },
        &mut tools,
    );
    live.flush(&history, &assistant, "", "", &tools)
        .unwrap();
    shard.read(|r| {
            let calls = r.tools(&assistant)?;
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0].input.as_deref(),
                Some(r#"{"command":"printf 'RICH_INPUT'"}"#)
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn mirrored_pipeline_completion_updates_one_row_with_the_changed_input() {
    let temp = tempfile::tempdir().unwrap();
    let stores=Arc::new(RuntimePaths::new(temp.path().to_owned()).unwrap().open_stores().unwrap());
    let store=deepseek_code_core::runtime::SessionStore::new(stores.clone());
    let session = store.create(temp.path(), "fixture", "fixture").unwrap();
    let assistant = store.append(&session, "assistant", "").unwrap();
    let shard = stores.open_session(&session).unwrap();
    let history = ExecutorHistory::Session(shard.clone());
    let mut live = BackgroundTranscript::default();
    let mut tools = Vec::new();
    live.observe(
        &EngineEvent::ToolUseDone {
            tool_use_id: "inv-scope-1".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command":"printf 'ORIGINAL'"}),
            output: "ORIGINAL".into(),
            is_error: false,
        },
        &mut tools,
    );
    // Desktop mirrors the same execution through PipelineToolResult.
    live.observe(
        &EngineEvent::PipelineToolResult {
            tool_use_id: "inv-scope-1".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command":"printf 'ORIGINAL'"}),
            output: "ORIGINAL".into(),
            is_error: false,
            completed_count: 1,
            total_count: 1,
        },
        &mut tools,
    );
    // A changed completion updates the same occurrence instead of adding one.
    live.observe(
        &EngineEvent::PipelineToolResult {
            tool_use_id: "inv-scope-1".into(),
            tool_name: "Bash".into(),
            tool_input: json!({"command":"printf 'REVISED'"}),
            output: "REVISED".into(),
            is_error: false,
            completed_count: 1,
            total_count: 1,
        },
        &mut tools,
    );
    live.flush(&history, &assistant, "", "", &tools)
        .unwrap();
    shard.read(|r| {
            let calls = r.tools(&assistant)?;
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0].input.as_deref(),
                Some(r#"{"command":"printf 'REVISED'"}"#)
            );
            assert_eq!(calls[0].output.as_deref(), Some("REVISED"));
            Ok(())
        })
        .unwrap();
}

#[test]
fn flush_keeps_dirty_when_the_database_is_busy() {
    let temp = tempfile::tempdir().unwrap();
    let stores=Arc::new(RuntimePaths::new(temp.path().to_owned()).unwrap().open_stores().unwrap());
    let store=deepseek_code_core::runtime::SessionStore::new(stores.clone());
    let session = store.create(temp.path(), "fixture", "fixture").unwrap();
    let assistant = store.append(&session, "assistant", "").unwrap();
    let shard = stores.open_session(&session).unwrap();
    let history = ExecutorHistory::Session(shard.clone());
    let mut live = BackgroundTranscript::default();
    let mut tools = Vec::new();
    live.observe(&EngineEvent::Text("streamed".into()), &mut tools);
    // Hold the writer like another process mid-checkpoint would.
    std::thread::scope(|scope| {
        let (entered,ready)=std::sync::mpsc::sync_channel(1);
        let (release,wait)=std::sync::mpsc::sync_channel(1);
        let writer=shard.clone();
        scope.spawn(move ||writer.write(|_|{
            entered.send(()).unwrap();
            wait.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            Ok(())
        }).unwrap());
        ready.recv().unwrap();
        let saved=live.flush(&history,&assistant,"streamed","",&tools);
        release.send(()).unwrap();
        assert!(saved.is_err());
        assert!(live.dirty, "a failed flush must retry on the next tick");
    });
    live.flush(&history, &assistant, "streamed", "", &tools)
        .unwrap();
    assert!(!live.dirty);
    shard.read(|r| {
            let message=r.messages()?.into_iter().find(|m|m.id==assistant).unwrap();
            assert_eq!(message.content, "streamed");
            Ok(())
        })
        .unwrap();
}
