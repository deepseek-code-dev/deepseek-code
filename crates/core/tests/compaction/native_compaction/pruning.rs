use super::*;

async fn cut(f: &Fixture) -> anyhow::Result<()> {
    compaction::compact(
        &f.engine,
        &f.store.db,
        &f.id,
        "gateway",
        "gpt-6-astra",
        "private focus",
    )
    .await?;
    Ok(())
}

fn reopen(f: &Fixture) -> anyhow::Result<SessionStore> {
    Ok(SessionStore::new(
        RuntimePaths::new(f.dir.path().join("data"))?.open_database()?,
    ))
}

async fn main_request(f: &Fixture) -> anyhow::Result<Value> {
    let mut history = reopen(f)?.model_history(&f.id, &ApiFormat::OpenAI)?;
    history.push(json!({"role":"user","content":"Continue"}));
    let request: ChatRequest = serde_json::from_value(
        json!({"conversation_id":f.id,"messages":history,
        "model":"gpt-6-astra","provider_id":"gateway","workspace_path":f.dir.path(),"max_tokens":8192}),
    )?;
    let mut events = f.engine.send_message(request).await?;
    while let Some(event) = events.recv().await {
        assert!(!format!("{event:?}").starts_with("Error"), "{event:?}");
    }
    Ok(f.seen.lock().unwrap().last().unwrap().clone())
}

fn users(body: &Value) -> Vec<&Value> {
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["role"] == "user")
        .collect()
}

#[tokio::test]
async fn native_echo_and_reopened_main_keep_skill_names_not_bodies() -> anyhow::Result<()> {
    use deepseek_code_core::services::turn_context::{self, Entry, InvokedSkill};
    let f = fixture(20).await;
    let root = f.dir.path().join("data");
    f.store.append_prompt(&f.id, "/guide", "typed")?;
    let history = f.store.model_history(&f.id, &ApiFormat::OpenAI)?;
    turn_context::attach_to_last(&root, &f.id, &history, vec!["HOOK_KEEP".into()])?;
    for i in 1..=5 {
        let content = format!("SKILL_BODY_{i} {}", "detail ".repeat(1000));
        let entry = Entry {
            skill: Some(InvokedSkill {
                name: format!("guide-{i}"),
                path: format!("/private/guide-{i}/SKILL.md"),
                content: content.clone(),
            }),
            ..turn_context::for_last(&history, vec![content]).unwrap()
        };
        turn_context::save(&root, &f.id, &entry)?;
    }
    f.store.append(&f.id, "assistant", "Received")?;
    cut(&f).await?;
    let main = main_request(&f).await?;
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for input in [&seen[0]["input"], &main["input"]] {
        let text = input.to_string();
        assert!(text.contains("/guide") && text.contains("HOOK_KEEP"));
        assert!(!text.contains("SKILL_BODY_") && !text.contains("/private/guide-"));
    }
    let input = main["input"].to_string();
    assert!(input.contains("guide-5, guide-4, guide-3, guide-2, guide-1"));
    assert!(input.contains("recall"));
    f.server.abort();
    Ok(())
}

#[tokio::test]
async fn zero_or_one_real_input_never_calls_the_auxiliary_model() -> anyhow::Result<()> {
    for n in 0..=2 {
        let f = fixture(18).await;
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(f.dir.path())
            .status()?
            .success());
        match n {
            0 => {
                f.store.append_hook_user(&f.id, "hook only")?;
                f.store
                    .append_prompt(&f.id, "host only", "task_notification")?;
            }
            1 => {
                f.store.append_prompt(&f.id, "one instruction", "typed")?;
            }
            _ => {
                f.store.append_user_content(
                    &f.id,
                    "two parts",
                    &json!([
                    {"type":"text","text":"part A"},{"type":"text","text":"part B"}]),
                    "typed",
                )?;
            }
        }
        cut(&f).await?;
        assert_eq!(f.seen.lock().unwrap().len(), 1);
        let main = main_request(&f).await?;
        let seen = f.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        if n > 0 {
            let input = main["input"].as_array().unwrap();
            assert_eq!(input.len(), 8);
            assert_eq!(users(&main).len(), 5);
            assert_eq!(input[0]["role"], "developer");
            assert_eq!(input[1]["role"], "user");
            assert!(!input[1].to_string().contains("<global_memory>"));
            assert_eq!(input[2]["role"], "assistant");
            assert_eq!(&input[3], users(&seen[0])[0]);
            assert_eq!(input[3]["content"].as_array().unwrap().len(), n);
            assert_eq!(input[4]["encrypted_content"], "opaque-B2");
            assert!(input[5].to_string().contains("# gitStatus"));
            assert!(input[6].to_string().contains("<global_memory>"));
            assert_eq!(main.to_string().matches("<global_memory>").count(), 1);
            assert_eq!(input[7]["content"][0]["text"], "Continue");
        }
        f.server.abort();
    }
    Ok(())
}

#[tokio::test]
async fn short_inputs_skip_pruning_and_identical_noop_survives_reopen() -> anyhow::Result<()> {
    let mut f = fixture(20).await;
    for text in ["A", "B"] {
        f.store.append_prompt(&f.id, text, "typed")?;
    }
    f.store.append_hook_user(&f.id, &"hook ".repeat(1500))?;
    cut(&f).await?;
    assert_eq!(f.seen.lock().unwrap().len(), 1);
    f.store.append_prompt(&f.id, &"x".repeat(5994), "typed")?;
    cut(&f).await?;
    {
        let seen = f.seen.lock().unwrap();
        assert_eq!(seen.len(), 3, "at 2000 tokens, run the auxiliary step");
        let candidates: Value =
            serde_json::from_str(users(&seen[2])[0]["content"][0]["text"].as_str().unwrap())?;
        assert_eq!(candidates.as_array().unwrap().len(), 3);
        assert_eq!(candidates[0]["parts"], json!(["A"]));
        assert_eq!(candidates[1]["parts"], json!(["B"]));
        assert!(!candidates.to_string().contains("hook"));
    }
    for count in [4, 5] {
        f.store = reopen(&f)?;
        f.store.append(&f.id, "assistant", "more activity")?;
        cut(&f).await?;
        let seen = f.seen.lock().unwrap();
        assert_eq!(seen.len(), count);
        assert!(!seen.last().unwrap().to_string().contains("user_pruning_v1"));
    }
    f.store.append_prompt(&f.id, "new constraint", "typed")?;
    cut(&f).await?;
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), 7);
    assert!(seen[6]["input"].to_string().contains("new constraint"));
    f.server.abort();
    Ok(())
}

#[tokio::test]
async fn preserves_native_record_and_skips_a_lone_multi_part_survivor() -> anyhow::Result<()> {
    let mut f = fixture(19).await;
    deepseek_code_core::data_layout::write_config_file(
        f.dir.path().join("data/config/settings.json"),
        r#"{"requestRecording":{"enabled":true}}"#,
    )?;
    f.store
        .append_prompt(&f.id, &"Old plan ".repeat(700), "typed")?;
    f.store.append_user_content(
        &f.id,
        "new plan",
        &json!([
        {"type":"text","text":"Replace the old plan"}, {"type":"text","text":"Keep receipts"}]),
        "typed",
    )?;
    cut(&f).await?;
    let records = f
        .dir
        .path()
        .join("data/diagnostics/request-records")
        .join(&f.id);
    let record: Value =
        serde_json::from_slice(&std::fs::read(records.join("compaction-0001.json"))?)?;
    assert_eq!(record["request_sequences"], json!([1, 2]));
    assert_eq!(record["compaction_input_tokens"], 150);
    let saved = &record["after_native_content"];
    let requests = f.seen.lock().unwrap().clone();
    let echoed = users(&requests[0]);
    assert_eq!(saved["items"][0], *echoed[0]);
    assert_eq!(saved["items"][1], *echoed[1]);
    assert_eq!(saved["model_projected"], true);
    assert_eq!(saved["model_items"], json!([echoed[1], saved["items"][2]]));
    let candidates: Value = serde_json::from_str(
        users(&requests[1])[0]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )?;
    assert_eq!(
        candidates[1],
        json!({"index":2,"parts":["Replace the old plan","Keep receipts"]})
    );
    f.store = reopen(&f)?;
    f.store.append(&f.id, "assistant", "Acknowledged")?;
    cut(&f).await?;
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(users(&seen[2]), vec![echoed[1]]);
    f.server.abort();
    Ok(())
}

#[tokio::test]
async fn prunes_only_echoed_typed_inputs_and_reuses_boundaries_after_reopen() -> anyhow::Result<()>
{
    let mut f = fixture(13).await;
    let labels = "Use red labels; never publish. ".repeat(210);
    let messages = [
        "Use red",
        "Save as CSV",
        "Use blue instead",
        "Save as CSV",
        "继续",
        "继续",
        &labels,
        "<task-notification>quote</task-notification>",
    ];
    let mut ids = Vec::new();
    for message in messages {
        ids.push(f.store.append_prompt(&f.id, message, "typed")?);
    }
    f.store.append_hook_user(&f.id, "hook text")?;
    f.store.append_user_content(
        &f.id,
        "image",
        &json!([{"type":"text","text":"image caption"},
        {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{PNG}")}}]),
        "typed",
    )?;
    let pending = "<task-notification>\n<task-id>pending</task-id>\n<status>running</status>\n<summary>building</summary>\n</task-notification>";
    f.store.append_prompt(&f.id, pending, "task_notification")?;
    cut(&f).await?;
    assert_eq!(
        f.seen.lock().unwrap().len(),
        2,
        "one native and one pruning POST"
    );
    f.store = reopen(&f)?;
    let first = f.store.model_history(&f.id, &ApiFormat::OpenAI)?;
    let items = &first[0]["provider_content"]["items"];
    assert_eq!(first[0]["provider_content"]["usage"]["input_tokens"], 150);
    assert_eq!(
        items[0]["content"],
        json!(messages[2..]
            .iter()
            .map(|text| json!({"type":"input_text","text":text}))
            .collect::<Vec<_>>())
    );
    assert_eq!(items[1]["content"][0]["text"], "hook text");
    assert_eq!(&items[2], users(&f.seen.lock().unwrap()[0])[9]);
    assert_eq!(
        items[3],
        json!({"type":"compaction","encrypted_content":"opaque-B2"})
    );
    f.store.append_prompt(&f.id, "Use green instead", "typed")?;
    cut(&f).await?;
    let main = main_request(&f).await?;
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), 5);
    assert_eq!(
        &seen[2]["input"].as_array().unwrap()[..4],
        items.as_array().unwrap()
    );
    for (request, expected) in [
        (&seen[1], messages.to_vec()),
        (&seen[3], [&messages[2..], &["Use green instead"]].concat()),
    ] {
        assert_eq!(request["model"], "gpt-6-astra");
        assert_eq!(request["reasoning"]["effort"], "medium");
        assert_eq!(request["max_output_tokens"], 4096);
        assert!(request.get("prompt_cache_key").is_none());
        assert!(request.get("tools").is_none() && request.get("tool_choice").is_none());
        assert_eq!(request["input"].as_array().unwrap().len(), 1);
        assert!(request["instructions"]
            .as_str()
            .unwrap()
            .contains("covered_by"));
        let candidates: Value =
            serde_json::from_str(users(request)[0]["content"][0]["text"].as_str().unwrap())?;
        assert_eq!(
            candidates,
            json!(expected
                .iter()
                .enumerate()
                .map(|(i, text)| json!({"index":i+1,"parts":[text]}))
                .collect::<Vec<_>>())
        );
        for private in [
            "opaque-B2",
            "image caption",
            "hook text",
            "private focus",
            "Tests remain pending",
            "<global_memory>",
            "# Working environment",
            "<task-id>pending",
        ] {
            assert!(!request.to_string().contains(private), "{private}");
        }
    }
    let replay = &main["input"];
    assert_eq!(replay[1]["role"], "assistant");
    assert_eq!(
        &replay[2]["content"].as_array().unwrap()[..],
        &items[0]["content"].as_array().unwrap()[1..]
    );
    assert_eq!(replay[3], items[1]);
    assert_eq!(replay[4], items[2]);
    assert_eq!(replay[5]["content"][0]["text"], "Use green instead");
    assert_eq!(replay[6], items[3]);
    assert_eq!(main.to_string().matches("<task-id>pending").count(), 1);
    assert!(!main.to_string().contains("covered_by"));
    for (id, text) in ids.iter().zip(messages) {
        assert_eq!(
            f.store
                .db
                .open_session(&f.id)?
                .read(|r| r.user_content(id))?,
            json!(text)
        );
    }
    let usage = f.store.db.shard_sql(&f.id, |conn| {
        let mut stmt = conn.prepare("SELECT json_extract(m.value,'$.stage'),r.input_tokens FROM deepseek_code_model_requests r JOIN deepseek_code_request_metadata m ON r.id=m.request_id WHERE json_extract(m.value,'$.kind')='compaction' ORDER BY r.rowid")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })??;
    assert_eq!(usage.len(), 4);
    for pair in usage.chunks_exact(2) {
        assert_eq!(pair, [("native".into(), 150), ("user-pruning".into(), 80)]);
    }
    f.server.abort();
    Ok(())
}

#[tokio::test]
async fn invalid_plan_transport_error_and_out_of_bounds_keep_the_native_window(
) -> anyhow::Result<()> {
    for mode in [14, 15, 17] {
        let f = fixture(mode).await;
        for text in ["A", &"B".repeat(6000)] {
            f.store.append_prompt(&f.id, text, "typed")?;
        }
        cut(&f).await?;
        let seen = f.seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "mode {mode}");
        let history = reopen(&f)?.model_history(&f.id, &ApiFormat::OpenAI)?;
        let items = history[0]["provider_content"]["items"].as_array().unwrap();
        assert!(items[..2].iter().eq(users(&seen[0])));
        assert_eq!(items[2]["encrypted_content"], "opaque-B2");
        f.server.abort();
    }
    Ok(())
}

#[tokio::test]
async fn timeout_keeps_both_inputs_and_commits_only_the_native_result() -> anyhow::Result<()> {
    let f = fixture(16).await;
    for text in ["A", &"B".repeat(6000)] {
        f.store.append_prompt(&f.id, text, "typed")?;
    }
    let mut pending = Box::pin(cut(&f));
    tokio::select! {
        result = &mut pending => panic!("ended before auxiliary request: {result:?}"),
        _ = f.arrived.notified() => {}
    }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(21)).await;
    tokio::select! {
        biased;
        result = &mut pending => panic!("old deadline still active: {result:?}"),
        _ = tokio::task::yield_now() => {}
    }
    tokio::time::advance(std::time::Duration::from_secs(25)).await;
    tokio::time::timeout(std::time::Duration::from_secs(1), pending).await??;
    tokio::time::resume();
    f.store.append(&f.id, "assistant", "more work")?;
    tokio::time::timeout(std::time::Duration::from_secs(5), cut(&f)).await??;
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), 3, "same candidates cool down after a timeout");
    let history = reopen(&f)?.model_history(&f.id, &ApiFormat::OpenAI)?;
    let items = history[0]["provider_content"]["items"].as_array().unwrap();
    assert!(items[..2].iter().eq(users(&seen[0])));
    assert_eq!(items[2]["encrypted_content"], "opaque-B2");
    f.server.abort();
    Ok(())
}

#[tokio::test]
async fn cancellation_or_history_change_during_pruning_cannot_commit() -> anyhow::Result<()> {
    for conflict in [false, true] {
        let f = fixture(16).await;
        for text in ["A", &"B".repeat(6000)] {
            f.store.append_prompt(&f.id, text, "typed")?;
        }
        let mut pending = Box::pin(cut(&f));
        tokio::select! {
            result = &mut pending => panic!("ended before auxiliary request: {result:?}"),
            _ = f.arrived.notified() => {}
        }
        if conflict {
            f.store.append_prompt(&f.id, "new input", "typed")?;
            f.released.notify_one();
            assert!(pending.await.is_err());
        } else {
            drop(pending);
        }
        assert_eq!(opaque_state_count(&f.store, &f.id), 0);
        assert_eq!(f.seen.lock().unwrap().len(), 2);
        f.server.abort();
    }
    Ok(())
}
