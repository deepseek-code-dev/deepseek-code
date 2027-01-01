use super::*;
use crate::{args::Cli, session::TurnOrigin};
use clap::Parser;
use deepseek_code_core::{
    runtime::SessionStore,
    services::{restart_requests as restart, session_goals as goals},
    tools::managed_work::RunningTask,
};

async fn fixture(url: &str) -> Result<(tempfile::TempDir, Session)> {
    let dir = tempfile::tempdir()?;
    let paths = RuntimePaths::new(dir.path().join("data"))?;
    let store = SessionStore::new(paths.open_database()?);
    let id = store.create(dir.path(), "fixture", "fixture")?;
    let selection = crate::config::Selection {
        provider_id: "fixture".into(),
        model: "fixture".into(),
        providers: vec![serde_json::from_value(serde_json::json!({
            "id":"fixture", "name":"Fixture", "base_url":url,
            "api_key":"unused", "api_format":"openai", "enabled":true,
            "models":[{"id":"fixture", "name":"Fixture", "enabled":true,
                "supports_vision":false, "supports_web_search":false}]
        }))?],
    };
    let cli = Cli::parse_from(["dcl", "--print"]);
    let session = Session::open(&cli, &paths, selection, Some(&id)).await?;
    Ok((dir, session))
}

#[tokio::test]
async fn pending_restart_yields_before_evaluation_and_only_host_consumes_it() -> Result<()> {
    let (_dir, session) = fixture("http://127.0.0.1:1").await?;
    let db = &session.store.db;
    let id = &session.id;
    let goal = goals::set(db, id, "verify replacement")?;
    goals::record_turn(db, id, &goal.id, 100, 2, 0)?;
    assert!(goals::advance(db, id, &goal.id, 10)?);
    for auto in [false, true] {
        restart::request(db, id, None, auto)?;
        assert!(session.next_goal_turn().await?.is_none());
        let current = goals::active(db, id)?.unwrap();
        assert_eq!(current.id, goal.id);
        assert_eq!(current.state, "active");
        assert_eq!((current.auto_continues, current.model_requests), (1, 2));
        let request = restart::take(db, id)?.unwrap();
        assert_eq!(matches!(request, restart::Request::Continue { .. }), auto);
        assert!(restart::take(db, id)?.is_none());
    }
    session.close().await
}

#[tokio::test]
async fn restart_goal_continuation_cannot_reset_the_run_budget() -> Result<()> {
    let (_dir, session) = fixture("http://127.0.0.1:1").await?;
    for (arg, limit, reason) in [
        ("--max-turns", "1", crate::background_commands::TURN_LIMIT),
        (
            "--max-requests",
            "2",
            crate::background_commands::REQUEST_LIMIT,
        ),
    ] {
        let cli = Cli::parse_from(["dcl", "--print", arg, limit]);
        let goal = goals::set(&session.store.db, &session.id, "verify upgrade")?;
        goals::record_turn(&session.store.db, &session.id, &goal.id, 100, 2, 0)?;
        session
            .turn(&cli, "resume", &mut None, TurnOrigin::GoalContinuation)
            .await?;
        let paused = goals::active(&session.store.db, &session.id)?.unwrap();
        assert_eq!(paused.id, goal.id);
        assert_eq!(paused.state, "paused");
        assert_eq!(paused.reason.as_deref(), Some(reason));
        assert_eq!((paused.turns, paused.model_requests), (1, 2));
    }
    session.close().await
}

#[tokio::test]
async fn wait_yields_without_stop_charge_and_independent_work_still_runs() -> Result<()> {
    let (_dir, session) = fixture("http://127.0.0.1:1").await?;
    let goal = goals::set(&session.store.db, &session.id, "verify build")?;
    let running = [RunningTask {
        id: "build-1".into(),
        kind: "shell",
        subject: "build".into(),
    }];
    let wait =
        || parse_goal_verdict(r#"{"status":"wait","reason":"building","next_step":"build-1"}"#);
    assert!(apply_goal_verdict(&session, &goal, wait()?, &[]).is_err());
    assert!(apply_goal_verdict(&session, &goal, wait()?, &running)?.is_none());
    let current = goals::active(&session.store.db, &session.id)?.unwrap();
    assert_eq!(current.state, "active");
    assert_eq!(current.auto_continues, 0);
    let work = parse_goal_verdict(
        r#"{"status":"continue","reason":"independent work","next_step":"prepare tests"}"#,
    )?;
    assert!(apply_goal_verdict(&session, &goal, work, &running)?
        .unwrap()
        .contains("prepare tests"));
    // Far past the Stop-hook cap of 8, then paused at the goal's own limit.
    let next = || {
        parse_goal_verdict(r#"{"status":"continue","reason":"more work","next_step":"go on"}"#)
    };
    for _ in 1..50 {
        assert!(apply_goal_verdict(&session, &goal, next()?, &running)?.is_some());
    }
    assert!(apply_goal_verdict(&session, &goal, next()?, &running)?.is_none());
    let paused = goals::active(&session.store.db, &session.id)?.unwrap();
    assert_eq!(paused.state, "paused");
    assert!(paused.reason.unwrap().contains("50 times"));
    goals::clear(&session.store.db, &session.id)?;
    assert!(apply_goal_verdict(&session, &goal, wait()?, &running)?.is_none());
    assert!(goals::active(&session.store.db, &session.id)?.is_none());
    session.close().await
}

#[tokio::test]
async fn terminal_task_notifications_wake_once_without_starting_a_new_goal_run() -> Result<()> {
    use crate::background_commands::wake_for_notifications;
    use deepseek_code_core::services::input_queue::QueueOrigin;
    use std::sync::{Arc, Mutex};

    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = requests.clone();
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let captured = captured.clone();
            async move {
                captured.lock().unwrap().push(body);
                ([ ("content-type", "text/event-stream") ], "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"noted\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (_dir, mut session) = fixture(&url).await?;
    let cli = Cli::parse_from(["dcl", "--print", "--permission-mode", "dont-ask"]);
    session.allow_automatic_wake();
    let goal = goals::set(&session.store.db, &session.id, "verify builds")?;
    for (i, status) in ["completed", "failed", "cancelled"].iter().enumerate() {
        let notice = format!("<task-notification><task-id>build-{i}</task-id><status>{status}</status></task-notification>");
        session
            .selected_session()?
            .enqueue_cli_input(QueueOrigin::TaskNotification, &notice)?;
        assert!(wake_for_notifications(&cli, &mut session, &mut None).await?);
        assert!(!wake_for_notifications(&cli, &mut session, &mut None).await?);
        let current = goals::active(&session.store.db, &session.id)?.unwrap();
        assert_eq!(current.id, goal.id);
        assert_eq!(current.turns, i as u64 + 1);
        let seen = requests.lock().unwrap();
        assert_eq!(seen.len(), i + 1);
        assert!(seen[i].to_string().contains(&format!("build-{i}")));
    }
    // A paused goal ignores reports. A queued message takes it up again, as a
    // typed one does.
    goals::pause(&session.store.db, &session.id, &goal.id, "connection lost")?;
    for (origin, state) in [
        (QueueOrigin::TaskNotification, "paused"),
        (QueueOrigin::User, "active"),
    ] {
        let shard = session.selected_session()?;
        shard.enqueue_cli_input(origin, "please continue")?;
        let item = shard
            .queue_items()?
            .into_iter()
            .find(|item| item.state == deepseek_code_core::services::input_queue::QueueState::Queued)
            .unwrap();
        session.dispatch_input(&cli, item, &mut None).await?;
        let current = goals::active(&session.store.db, &session.id)?.unwrap();
        assert_eq!(current.state, state);
    }
    server.abort();
    session.close().await
}
