#[cfg(test)]
use crate::fixture_sql::FixtureSql;
use super::{Cli, RuntimePaths, Selection, Session};
use serde_json::json;
use std::ffi::OsString;

fn selection(limit: u32) -> Selection {
    Selection {
        provider_id: "test-provider".into(),
        model: "test-model".into(),
        providers: vec![serde_json::from_value(json!({
            "id":"test-provider","name":"Display name","enabled":true,
            "api_format":"openai","api_key":"fixture","base_url":"http://127.0.0.1:1",
            "models":[{"id":"test-model","name":"Test","enabled":true,
                "supports_web_search":false,"max_tokens":limit}]
        }))
        .unwrap()],
    }
}

fn cli(args: &[&str]) -> Cli {
    Cli::try_parse_with_mode_source(std::iter::once("dcl").chain(args.iter().copied())).unwrap()
}

#[tokio::test]
async fn cold_resume_survives_unrelated_catalog_changes_without_authorizing_new_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let mut original = selection(137);
    for id in ["other", "rotating"] {
        let mut provider = original.providers[0].clone();
        provider.id = id.into();
        original.providers.push(provider);
    }
    let mut changed = original.providers.clone();
    let owner = Session::open(&cli(&[]), &paths, original, None)
        .await
        .unwrap();
    let id = owner.id.clone();
    owner.close().await.unwrap();
    changed[0].models[0].max_tokens = Some(4096);
    let mut extra = changed[1].models[0].clone();
    extra.id = "added".into();
    changed[1].models.push(extra);
    changed[2].api_key = "different-account".into();
    let mut fresh = changed[0].clone();
    fresh.id = "new".into();
    changed.push(fresh);
    let mut candidate = selection(4096);
    candidate.providers = changed;
    let mut resumed = Session::open(&cli(&["--resume", &id]), &paths, candidate, Some(&id))
        .await
        .unwrap();
    let active = resumed.launch_provider().await.unwrap();
    assert_eq!(active.model.max_tokens, Some(137));
    assert_eq!(resumed.binding_state().generation, 1);
    assert!(resumed.sdk_resolve_model("other::test-model").await.is_ok());
    for selector in ["other::added", "rotating::test-model", "new::test-model"] {
        assert!(
            resumed.sdk_resolve_model(selector).await.is_err(),
            "{selector}"
        );
        assert!(resumed.sdk_set_model(selector).await.is_err(), "{selector}");
    }
    crate::worker_binding::validate_worker_snapshot(&paths, &id, &resumed.binding_state()).unwrap();
    resumed.sdk_set_model("other::test-model").await.unwrap();
    assert_eq!(
        resumed.launch_provider().await.unwrap().provider.id,
        "other"
    );
    assert!(resumed
        .sdk_resolve_model("rotating::test-model")
        .await
        .is_err());
}

#[tokio::test]
async fn restart_continuation_requires_the_original_account() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let owner = Session::open(&cli(&[]), &paths, selection(137), None)
        .await
        .unwrap();
    let id = owner.id.clone();
    owner.close().await.unwrap();
    let args = cli(&[
        "--resume",
        &id,
        "--binding-generation",
        "1",
        "--restart-continue",
    ]);
    let mut rotated = selection(137);
    rotated.providers[0].api_key.push_str("-rotated");
    let observer = Session::open(&args, &paths, rotated, Some(&id))
        .await
        .unwrap();
    let error = crate::restart::check_continuation(&args, &observer)
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("credentials or cloud account changed"));
    assert!(observer.binding_state().observation_only);
}

#[tokio::test]
async fn restart_handoff_and_plain_observation_never_publish() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let startup = cli(&["--model", "test-model", "--max-tokens", "137"]);
    let owner = Session::open(&startup, &paths, selection(137), None)
        .await
        .unwrap();
    owner
        .store
        .db
        .directory_sql(|db| {
            db.execute_batch(
                "CREATE TRIGGER reject_write BEFORE UPDATE OF provider,model ON deepseek_code_conversations
         BEGIN SELECT RAISE(ABORT,'observer attempted binding write'); END;",
            )
        })
        .unwrap()
        .unwrap();
    let observer = cli(&["--resume", &owner.id]);
    let launch = crate::restart::resume(&startup, &owner).unwrap();
    let replacement = Cli::try_parse_with_mode_source(
        std::iter::once(OsString::from("dcl")).chain(launch.arguments),
    )
    .unwrap();
    // A previous-version originator may still send explicit flags alongside its generation.
    let old_handoff = cli(&[
        "--resume",
        &owner.id,
        "--binding-generation",
        "1",
        "--model",
        "test-model",
    ]);
    for args in [observer, replacement, old_handoff] {
        assert!(!args.changes_binding());
        let session = Session::open(&args, &paths, selection(4096), Some(&owner.id))
            .await
            .unwrap();
        assert_eq!(session.binding_state().generation, 1);
        assert_eq!(
            session.launch_provider().await.unwrap().model.max_tokens,
            Some(137)
        );
    }
    assert_eq!(
        owner.store.db.observed_binding(&owner.id)
            .unwrap()
            .generation,
        1
    );
}

#[tokio::test]
async fn rejected_relaunch_keeps_only_the_winning_token_cap() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let startup = cli(&["--model", "test-model", "--max-tokens", "137"]);
    let mut owner = Session::open(&startup, &paths, selection(137), None)
        .await
        .unwrap();
    let stale = cli(&[
        "--resume",
        &owner.id,
        "--binding-generation",
        "1",
        "--max-tokens",
        "137",
    ]);
    owner.switch(&paths, selection(4096)).await.unwrap();
    let session = Session::open(&stale, &paths, selection(137), Some(&owner.id))
        .await
        .unwrap();
    let active = session.launch_provider().await.unwrap();
    assert_eq!(active.model.max_tokens, Some(4096));
    assert!(crate::restart::check_continuation(&stale, &session)
        .await
        .is_err());
    let turn = crate::background_commands::turn_arguments(
        &stale,
        &paths,
        &session,
        &session.id,
        "probe",
        crate::session::TurnOrigin::User("probe"),
        &active,
    )
    .unwrap();
    assert!(!turn.iter().any(|arg| arg.contains("137")));
    let launch = crate::restart::resume(&stale, &session).unwrap();
    let next = Cli::try_parse_with_mode_source(
        std::iter::once(OsString::from("dcl")).chain(launch.arguments),
    )
    .unwrap();
    assert_eq!(next.max_tokens, None);
    assert_eq!(next.binding_generation, Some(2));
}

#[tokio::test]
async fn rejected_clear_rolls_back_the_conversation_and_binding() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let mut session = Session::open(&cli(&[]), &paths, selection(137), None)
        .await
        .unwrap();
    let original = session.id.clone();
    session
        .store
        .db
        .directory_sql(|db| {
            db.execute_batch(
                "CREATE TRIGGER reject_clear BEFORE INSERT ON deepseek_code_cli_binding_revisions
         BEGIN SELECT RAISE(ABORT,'clear binding rejected'); END;",
            )
        })
        .unwrap()
        .unwrap();
    for _ in 0..2 {
        assert!(
            format!("{:#}", session.clear().await.unwrap_err()).contains("clear binding rejected")
        );
        assert_eq!(session.id, original);
        for table in [
            "deepseek_code_conversations",
            "deepseek_code_cli_binding_generations",
            "deepseek_code_cli_binding_revisions",
        ] {
            let count: u64 = session
                .store
                .db
                .directory_sql(|db| {
                    db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                })
                .unwrap()
                .unwrap();
            assert_eq!(count, 1, "{table}");
        }
    }
}

#[tokio::test]
async fn resume_race_returns_an_error_and_keeps_the_source_handle() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let source = Session::open(&cli(&[]), &paths, selection(137), None)
        .await
        .unwrap();
    let mut destination = Session::open(&cli(&[]), &paths, selection(137), None)
        .await
        .unwrap();
    let observed = (*destination.binding_state()).clone();
    destination.switch(&paths, selection(4096)).await.unwrap();
    let error = source
        .prepare_resumed_binding(
            &destination.store.db.open_session(&destination.id).unwrap(),
            observed,
        )
        .unwrap_err();
    assert!(error.to_string().contains("binding changed during refresh"));
    assert_eq!(source.binding_state().generation, 1);
    assert_eq!(
        source.launch_provider().await.unwrap().model.max_tokens,
        Some(137)
    );
}

#[tokio::test]
async fn rejected_launch_drops_its_prompt_before_dispatch_in_both_modes() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let mut winner = Session::open(&cli(&[]), &paths, selection(137), None)
        .await
        .unwrap();
    let mut launch = cli(&[
        "--resume",
        &winner.id,
        "--model",
        "test-model",
        "for the rejected selection",
    ]);
    launch.observed_generation = Some(winner.binding_state().generation);
    winner.switch(&paths, selection(4096)).await.unwrap();
    let loser = Session::open(&launch, &paths, selection(256), Some(&winner.id))
        .await
        .unwrap();
    for single in [false, true] {
        let mut prompt = launch.prompt.clone().unwrap();
        let admission = loser.admit_launch_prompt(&mut prompt, single);
        assert!(prompt.is_empty());
        if single {
            assert!(admission
                .unwrap_err()
                .to_string()
                .contains("prompt was not sent"));
        } else {
            admission.unwrap();
            assert_eq!(
                loser.launch_provider().await.unwrap().model.max_tokens,
                Some(4096)
            );
        }
    }
}

#[tokio::test]
async fn startup_effort_survives_model_switch_without_changing_global_default() {
    use crate::session_commands::{session_effort, status_bar};
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let flag = cli(&["--effort", "xhigh"]);
    let mut session = Session::open(&flag, &paths, selection(4096), None).await.unwrap();
    assert_eq!(status_bar(&session).await.effort, "xhigh");
    assert_eq!(crate::session_commands::effective_effort(&session, None).unwrap().as_deref(), Some("xhigh"));
    let mut next = selection(4096);
    next.model = "limited".into();
    let model = &mut next.providers[0].models[0];
    model.id = next.model.clone();
    model.thinking_level_map = Some(serde_json::from_value(json!({"high":"high"})).unwrap());
    let catalog = crate::config::Selection {
        providers: next.providers.clone(),
        model: next.model.clone(),
        ..selection(4096)
    };
    session.switch(&paths, next).await.unwrap();
    assert_eq!(status_bar(&session).await.effort, "high");
    assert_eq!(session_effort(&session).unwrap().as_deref(), Some("xhigh"));
    assert_eq!(crate::config::default_effort(&paths).unwrap(), None);
    let id = session.id.clone();
    session.close().await.unwrap();
    let resumed = Session::open(&cli(&[]), &paths, catalog, Some(&id)).await.unwrap();
    assert_eq!(status_bar(&resumed).await.effort, "high");
    resumed.close().await.unwrap();
}

#[tokio::test]
async fn step_effort_starts_from_launch_option() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let flag = cli(&["--effort", "xhigh"]);
    let session = Session::open(&flag, &paths, selection(4096), None).await.unwrap();
    crate::session_commands::step_effort(&session, false).await.unwrap();
    assert_eq!(crate::session_commands::status_bar(&session).await.effort, "high");
    session.close().await.unwrap();
}

#[tokio::test]
async fn model_effort_updates_requests_and_status_without_overwriting_preferences() {
    use crate::session_commands::{handle, session_effort, status_bar, step_effort};
    use deepseek_code_core::db::session_store::settings::Effort;
    assert_eq!(cli(&["--effort", "minimal"]).effort.as_deref(), Some("minimal"));
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let mut session = Session::open(&cli(&[]), &paths, selection(4096), None).await.unwrap();
    handle("/effort", "xhigh", &paths, &mut session).await.unwrap();
    for (name, reasoning, expected) in [("limited", true, "high"), ("plain", false, ""), ("test-model", true, "xhigh")] {
        let mut next = selection(4096);
        next.model = name.into();
        let model = &mut next.providers[0].models[0];
        model.id = name.into();
        model.reasoning = Some(reasoning);
        if name == "limited" {
            model.thinking_level_map = Some(serde_json::from_value(json!({"minimal":"minimal", "high":"high"})).unwrap());
        }
        session.switch(&paths, next).await.unwrap();
        let bar = status_bar(&session).await;
        assert_eq!(bar.model, name);
        assert_eq!(bar.effort, expected);
        let request = session.request_template(session.admitted_request_launch()).await.unwrap();
        assert_eq!(request.effort.as_deref(), (!expected.is_empty()).then_some(expected));
        if name == "limited" {
            assert!(handle("/effort", "xhigh", &paths, &mut session).await.is_err());
            step_effort(&session, true).await.unwrap(); // Already at this model's maximum.
        } else if !reasoning {
            assert!(step_effort(&session, true).await.is_err());
        }
        assert_eq!(session_effort(&session).unwrap().as_deref(), Some("xhigh"));
        assert_eq!(crate::config::default_effort(&paths).unwrap(), Some(Effort::Xhigh));
    }
    assert!(handle("/effort", "minimal", &paths, &mut session).await.is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn interactive_effort_is_remembered_only_for_new_sessions_without_a_flag() {
    use crate::session_commands::{effective_effort, handle, session_effort, set_effort};
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let plain = cli(&[]);
    let mut first = Session::open(&plain, &paths, selection(137), None).await.unwrap();
    handle("/effort", "high", &paths, &mut first).await.unwrap();
    assert!(handle("/effort", "invalid", &paths, &mut first).await.is_err());
    let id = first.id.clone();
    first.close().await.unwrap();

    let flag = cli(&["--effort", "low"]);
    let temporary = Session::open(&flag, &paths, selection(137), None).await.unwrap();
    assert_eq!(effective_effort(&temporary, flag.effort.as_deref()).unwrap().as_deref(), Some("low"));
    set_effort(&temporary, Some("medium")).unwrap(); // SDK changes stay local.
    temporary.close().await.unwrap();

    let mut fresh = Session::open(&plain, &paths, selection(137), None).await.unwrap();
    assert_eq!(session_effort(&fresh).unwrap().as_deref(), Some("high"));
    handle("/effort", "default", &paths, &mut fresh).await.unwrap();
    assert_eq!(session_effort(&fresh).unwrap(), None);
    fresh.close().await.unwrap();
    let cleared = Session::open(&plain, &paths, selection(137), None).await.unwrap();
    assert_eq!(session_effort(&cleared).unwrap(), None);
    cleared.close().await.unwrap();
    let resumed = Session::open(&plain, &paths, selection(137), Some(&id)).await.unwrap();
    assert_eq!(session_effort(&resumed).unwrap().as_deref(), Some("high"));
    resumed.close().await.unwrap();
}

#[tokio::test]
async fn rejected_picker_preserves_winner_settings_and_saves_effort_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let mut winner = Session::open(&cli(&[]), &paths, selection(137), None)
        .await
        .unwrap();
    let mut picker = Session::open(&cli(&[]), &paths, selection(137), Some(&winner.id))
        .await
        .unwrap();
    winner.switch(&paths, selection(4096)).await.unwrap();
    let key = "cli.session";
    let settings = r#"{"effort":"high","autocompact_percent":70,"extra":true}"#;
    winner
        .store
        .db
        .shard_sql(&winner.id, |c| {
            c.execute(
                "INSERT INTO deepseek_code_peripheral_settings(key,value) VALUES(?1,?2)",
                (&key, settings),
            )
        })
        .unwrap()
        .unwrap();
    let value = || {
        winner
            .store
            .db
            .shard_sql(&winner.id, |c| {
                c.query_row(
                    "SELECT value FROM deepseek_code_peripheral_settings WHERE key=?1",
                    [&key],
                    |r| r.get::<_, String>(0),
                )
            })
            .unwrap()
            .unwrap()
    };
    assert!(picker
        .switch_with_effort(&paths, Some(selection(256)), Some(Some("low")))
        .await
        .is_err());
    assert_eq!(value(), settings);
    let version = picker.binding_state().generation;
    winner
        .store
        .db
        .directory_sql(|c| {
            c.execute_batch("CREATE TRIGGER reject_effort BEFORE INSERT ON deepseek_code_cli_binding_efforts BEGIN SELECT RAISE(ABORT,'effort write rejected'); END;")
        })
        .unwrap()
        .unwrap();
    assert!(picker
        .switch_with_effort(&paths, Some(selection(256)), Some(Some("low")))
        .await
        .is_err());
    assert_eq!(
        winner.store.db.observed_binding(&winner.id)
            .unwrap()
            .generation,
        version
    );
    assert_eq!(value(), settings);
    winner
        .store
        .db
        .directory_sql(|c| c.execute_batch("DROP TRIGGER reject_effort"))
        .unwrap()
        .unwrap();
    picker
        .switch_with_effort(&paths, Some(selection(256)), Some(Some("low")))
        .await
        .unwrap();
    // A fresh reader applies the effort committed with the binding generation.
    use deepseek_code_core::db::session_store::settings::{Effort, PREFERENCES};
    let reopened = paths.open_database().unwrap().open_session(&winner.id).unwrap();
    let preferences = reopened.read(|r| r.setting(PREFERENCES)).unwrap().unwrap();
    assert_eq!(preferences.effort, Some(Effort::Low));
    let updated: serde_json::Value = serde_json::from_str(&value()).unwrap();
    assert_eq!(
        updated,
        json!({"effort":"low","autocompact_percent":70,"extra":true})
    );
}

#[tokio::test]
async fn unstamped_worker_adopts_the_authoritative_revision_without_publishing() {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().into()).unwrap();
    let mut owner = Session::open(&cli(&[]), &paths, selection(137), None)
        .await
        .unwrap();
    owner.switch(&paths, selection(4096)).await.unwrap();
    let worker = Session::open_with_registration(
        &cli(&["--resume", &owner.id]),
        &paths,
        selection(128),
        Some(&owner.id),
        crate::local_coordination::RegistrationMode::HostOwned,
        None,
    )
    .await
    .unwrap();
    let private = crate::worker_binding::observe_worker(
        &paths,
        &owner.store.db,
        &owner.id,
        Some(&owner.binding),
        || anyhow::bail!("No launch credentials available"),
    )
    .await
    .unwrap();
    assert!(!private.observation_only);
    assert_eq!(private.active().unwrap().model.max_tokens, Some(4096));
    assert_eq!(owner.binding_state().generation, 2);
    assert_eq!(worker.binding_state().generation, 2);
    assert_eq!(
        worker.launch_provider().await.unwrap().model.max_tokens,
        Some(4096)
    );
    assert_eq!(
        owner.store.db.observed_binding(&owner.id)
            .unwrap()
            .generation,
        2
    );
}
