use axum::{
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use deepseek_code_core::{
    cache::FileCache,
    native_engine::{
        engine_core::ChatRequest,
        provider_manager::{ApiFormat, Provider, ProviderManager},
        request_context::ContextUsage,
        tool_loop::EngineEvent,
        NativeEngine,
    },
    runtime::{self, RuntimePaths, SessionStore},
    services::compaction,
};
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

const PORTABLE: &str = "PORTABLE_SUMMARY_FROM_GPT";

#[derive(Clone)]
enum SourceReply {
    Success,
    Unauthorized,
    Wait(Arc<Notify>),
    Pause(Arc<Notify>, Arc<Notify>),
}

fn gpt_native_window() -> Value {
    json!([
        {"role":"user","content":[{"type":"input_text","text":"Finish 中文 tests"}]},
        {"type":"reasoning","id":"reasoning-id","encrypted_content":"exact signed reasoning"},
        {"type":"compaction","id":"compact-id","encrypted_content":"opaque exact content"}
    ])
}

#[derive(Clone, Debug)]
struct RecordedCall {
    endpoint: &'static str,
    is_compaction: bool,
    body: Value,
}

struct Fixture {
    dir: tempfile::TempDir,
    store: SessionStore,
    id: String,
    engine: NativeEngine,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    server: tokio::task::JoinHandle<()>,
    boundary: String,
    providers: Vec<Provider>,
}

async fn fixture(source: SourceReply) -> Fixture {
    deepseek_code_core::config::OrchestrationConfig::init_global().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let id = store.create(dir.path(), "gpt-6-astra", "gateway").unwrap();
    store.append(&id, "user", "Finish 中文 tests").unwrap();
    store
        .append(&id, "assistant", "Tests remain pending")
        .unwrap();

    let calls = Arc::new(Mutex::new(Vec::new()));

    let compact_calls = calls.clone();
    let responses_calls = calls.clone();
    let chat_calls = calls.clone();

    let app = Router::new()
        .route(
            "/tools/codex/v1/responses/compact",
            post(move |Json(body): Json<Value>| {
                let calls = compact_calls.clone();
                async move {
                    let model = body["model"].as_str().unwrap_or_default().to_owned();
                    calls.lock().unwrap().push(RecordedCall {
                        endpoint: "responses/compact",
                        is_compaction: true,
                        body,
                    });
                    if model != "gpt-6-astra" {
                        return (
                            StatusCode::NOT_FOUND,
                            Json(json!({"error":"native compact unsupported for model"})),
                        )
                            .into_response();
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "object": "response.compaction",
                            "output": gpt_native_window(),
                            "usage": {"input_tokens": 150, "output_tokens": 77}
                        })),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/tools/codex/v1/responses",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let calls = responses_calls.clone();
                let source = source.clone();
                async move {
                    let is_compaction = headers
                        .get("x-dcl-request-kind")
                        .is_some_and(|kind| kind == "compaction");
                    let is_handoff = is_compaction && body["model"] == "gpt-6-astra";
                    calls.lock().unwrap().push(RecordedCall {
                        endpoint: "responses",
                        is_compaction,
                        body,
                    });
                    let reply = if is_handoff {
                        match source {
                            SourceReply::Success => PORTABLE,
                            SourceReply::Unauthorized => return (
                                StatusCode::UNAUTHORIZED,
                                Json(json!({"error":{"message":"expired authorization"}})),
                            ).into_response(),
                            SourceReply::Wait(arrived) => {
                                arrived.notify_one();
                                std::future::pending().await
                            }
                            SourceReply::Pause(arrived, resume) => {
                                arrived.notify_one();
                                resume.notified().await;
                                PORTABLE
                            }
                        }
                    } else if is_compaction {
                        "TARGET_REPLAY"
                    } else {
                        "DEEPSEEK_RESPONSES_REPLY"
                    };
                    let data = json!({
                        "type": "response.completed",
                        "response": {
                            "id": "resp-1",
                            "status": "completed",
                            "output": [{"type":"message","role":"assistant","content":[{"type":"output_text","text":reply}]}],
                            "usage": {"input_tokens": 60, "output_tokens": 12}
                        }
                    });
                    let delta = format!(
                        "event: response.output_text.delta\ndata: {}\n\n",
                        json!({"type":"response.output_text.delta","delta":reply})
                    );
                    (
                        [("Content-Type", "text/event-stream")],
                        format!("{delta}event: response.completed\ndata: {data}\n\n"),
                    ).into_response()
                }
            }),
        )
        .route(
            "/deepseek/v1/chat/completions",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let calls = chat_calls.clone();
                async move {
                    let is_compaction = headers
                        .get("x-dcl-request-kind")
                        .is_some_and(|kind| kind == "compaction");
                    let reply = if is_compaction {
                        "TARGET_CHAT_REPLAY"
                    } else {
                        "DEEPSEEK_CHAT_REPLY"
                    };
                    calls.lock().unwrap().push(RecordedCall {
                        endpoint: "chat/completions",
                        is_compaction,
                        body,
                    });
                    let chunk = json!({
                        "id": "chatcmpl-1",
                        "choices": [{"index": 0, "delta": {"content": reply}, "finish_reason": null}]
                    });
                    (
                        [("content-type", "text/event-stream")],
                        format!(
                            "data: {chunk}\n\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
                        ),
                    )
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let gateway: Provider = serde_json::from_value(json!({
        "id": "gateway",
        "name": "gateway",
        "builtin_id": "openai",
        "api_format": "openai",
        "base_url": format!("http://{addr}/tools/codex/v1"),
        "api_key": "gateway-key",
        "enabled": true,
        "models": [
            {"id": "gpt-6-astra", "name": "gpt-6-astra", "api": "openai-responses", "enabled": true, "supports_web_search": false, "max_tokens": 8192, "context_window": 256000},
            {"id": "deepseek-v4.1-flash", "name": "deepseek-v4.1-flash", "api": "openai-responses", "enabled": true, "supports_web_search": false, "max_tokens": 8192, "context_window": 256000}
        ]
    }))
    .unwrap();
    let deepseek: Provider = serde_json::from_value(json!({
        "id": "deepseek",
        "name": "deepseek",
        "api_format": "openai",
        "base_url": format!("http://{addr}/deepseek/v1"),
        "api_key": "deepseek-key",
        "enabled": true,
        "models": [
            {"id": "deepseek-chat", "name": "deepseek-chat", "enabled": true, "supports_web_search": false, "max_tokens": 32000, "context_window": 196000}
        ]
    }))
    .unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let providers = vec![gateway, deepseek];
    let engine = make_engine(&paths, &store, providers.clone());
    let boundary = compaction::compact(
        &engine,
        &store.db,
        &id,
        "gateway",
        "gpt-6-astra",
        "Keep pending work",
    )
    .await
    .unwrap()
    .message_id;
    Fixture {
        dir,
        store,
        id,
        engine,
        calls,
        server,
        boundary,
        providers,
    }
}

fn make_engine(
    paths: &RuntimePaths,
    store: &SessionStore,
    providers: Vec<Provider>,
) -> NativeEngine {
    let permissions = runtime::default_permissions();
    permissions.set_mode(deepseek_code_core::permissions::PermissionMode::BypassPermissions);
    runtime::create_engine(
        paths,
        store.db.clone(),
        Arc::new(tokio::sync::Mutex::new(ProviderManager::in_memory(
            providers,
            paths.data_dir.join("config/providers.json"),
        ))),
        permissions,
        Arc::new(FileCache::new()),
    )
}

fn submit(
    store: &SessionStore,
    id: &str,
    dir: &std::path::Path,
    provider: &str,
    model: &str,
    prompt: &str,
) -> ChatRequest {
    store.append(id, "user", prompt).unwrap();
    serde_json::from_value(json!({
        "conversation_id": id,
        "messages": store.model_history(id, &ApiFormat::OpenAI).unwrap(),
        "model": model,
        "provider_id": provider,
        "workspace_path": dir,
        "max_tokens": 8192
    }))
    .unwrap()
}

fn source_input(calls: &[RecordedCall]) -> String {
    assert_eq!(calls[0].endpoint, "responses/compact");
    assert_eq!(calls[0].body["model"], "gpt-6-astra");
    assert_eq!(
        calls.iter().filter(|c| c.is_compaction).count(),
        2,
        "{calls:?}"
    );
    let summary = &calls[1];
    assert_eq!(summary.endpoint, "responses");
    assert!(summary.is_compaction);
    assert_eq!(summary.body["model"], "gpt-6-astra");
    assert_eq!(summary.body["max_output_tokens"], 8192);
    assert_eq!(summary.body["tool_choice"], "none");
    assert!(summary.body["prompt_cache_key"].is_string());
    assert_eq!(
        summary.body["prompt_cache_key"],
        calls[0].body["prompt_cache_key"]
    );
    let input = summary.body["input"].as_array().unwrap();
    assert!(
        input.starts_with(gpt_native_window().as_array().unwrap()),
        "{input:?}"
    );
    let text = summary.body["input"].to_string();
    // The assistant message preceding the native cut must not be read back from disk.
    assert!(!text.contains("Tests remain pending"), "{text}");
    text
}

fn assert_portable(input: &Value, submission: &str) {
    let text = input.to_string();
    assert_eq!(text.matches(PORTABLE).count(), 1, "{text}");
    assert_eq!(text.matches(submission).count(), 1, "{text}");
    for excluded in [
        "opaque exact content",
        "exact signed reasoning",
        "Finish 中文 tests",
        "Tests remain pending",
        "Followup after compact",
        "Followup GPT reply",
    ] {
        assert!(!text.contains(excluded), "unexpected {excluded}: {text}");
    }
}

fn assert_coverage(f: &Fixture, covered_through: &str) {
    let metadata = f
        .store
        .db
        .open_session(&f.id)
        .unwrap()
        .read(|r| {
            let latest = r
                .messages()?
                .into_iter()
                .rev()
                .find(|row| row.is_compact_boundary)
                .unwrap();
            r.message_metadata(&latest.id)
        })
        .unwrap()
        .unwrap();
    let portable = &metadata["portableSummaryV1"];
    assert_eq!(portable["source_boundary_id"], f.boundary);
    assert_eq!(portable["covered_through_message_id"], covered_through);
    assert_eq!(portable["source_provider"], "gateway");
    assert_eq!(portable["source_model"], "gpt-6-astra");
    assert_eq!(portable["input_tokens"], 60);
    assert_eq!(portable["output_tokens"], 12);
}

async fn drain_turn(mut events: tokio::sync::mpsc::Receiver<EngineEvent>) -> Vec<EngineEvent> {
    let mut collected = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(event) = events.recv().await {
            assert!(!format!("{event:?}").starts_with("Error"), "{event:?}");
            collected.push(event);
        }
    })
    .await
    .unwrap();
    collected
}

#[tokio::test]
async fn gpt_native_compaction_then_switch_to_deepseek_responses_recompacts_and_continues() {
    let Fixture {
        dir,
        store,
        id,
        engine,
        calls,
        server,
        boundary,
        providers,
    } = fixture(SourceReply::Success).await;
    let prompt = "Continue on DeepSeek Responses";
    let request = submit(
        &store,
        &id,
        dir.path(),
        "gateway",
        "deepseek-v4.1-flash",
        prompt,
    );
    let events = drain_turn(engine.send_message(request).await.unwrap()).await;
    let notice = events
        .iter()
        .find_map(|event| match event {
            EngineEvent::CompactionNotice(msg) if msg.starts_with("Model handoff completed") => {
                Some(msg)
            }
            _ => None,
        })
        .expect("expected handoff CompactionNotice");
    let completions = events.iter().filter(|e| matches!(e, EngineEvent::CompactionNotice(text) if text.contains("messages summarized"))).count();
    assert_eq!(completions, 1);
    let saved = store
        .db
        .open_session(&id)
        .unwrap()
        .read(|r| {
            r.compaction_notice(
                &r.messages()?
                    .into_iter()
                    .rev()
                    .find(|row| row.is_compact_boundary)
                    .unwrap()
                    .id,
            )
        })
        .unwrap()
        .unwrap();
    assert!(notice.ends_with(&saved.notice().join("\n")));
    assert!(notice.contains("Summary saved to:"), "{notice}");

    let recorded = calls.lock().unwrap().clone();
    assert_eq!(recorded.len(), 3, "{recorded:?}");
    let summary_input = source_input(&recorded);
    assert!(!summary_input.contains(prompt), "{summary_input}");
    assert!(
        !summary_input.contains("Summary focus requested by the user:"),
        "{summary_input}"
    );
    let turn_call = recorded
        .iter()
        .find(|c| c.endpoint == "responses" && !c.is_compaction)
        .expect("expected DeepSeek Responses turn request");
    assert_eq!(turn_call.body["model"], "deepseek-v4.1-flash");
    assert_eq!(saved.context_tokens_before, Some(60));
    let mut prefix = turn_call.body.clone();
    let submitted = prefix["input"].as_array_mut().unwrap().pop().unwrap();
    assert_eq!(submitted["role"], "user");
    assert!(submitted["content"]
        .to_string()
        .contains("Continue on DeepSeek Responses"));
    let retained = deepseek_code_core::native_engine::request_context::ContextUsage::from_body(
        "openai-responses",
        &prefix,
        None,
        0,
    );
    assert_eq!(saved.context_tokens_after, retained.estimated_input_tokens);
    assert_portable(&turn_call.body["input"], prompt);
    assert_portable(
        &json!(store.model_history(&id, &ApiFormat::OpenAI).unwrap()),
        prompt,
    );
    let native = store
        .db
        .open_session(&id)
        .unwrap()
        .read(|r| r.native_compaction_boundary(&boundary))
        .unwrap()
        .unwrap();
    assert_eq!(native["items"], gpt_native_window());

    let export_dir = dir
        .path()
        .join("data")
        .join("cache")
        .join("compactions")
        .join(&id);
    let md_paths: Vec<std::path::PathBuf> = std::fs::read_dir(&export_dir)
        .unwrap()
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            (path.extension().and_then(|e| e.to_str()) == Some("md")).then_some(path)
        })
        .collect();
    let normalize = |raw: &str| raw.replace('\\', "/").replace("//?/", "");
    let normalized_notice = normalize(notice);
    assert!(
        md_paths
            .iter()
            .any(|path| normalized_notice.contains(&normalize(&path.display().to_string()))),
        "notice missing exported path: {notice} ({md_paths:?})"
    );
    let exported: Vec<String> = md_paths
        .iter()
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect();
    assert!(
        exported.iter().any(|text| text.contains(PORTABLE)),
        "{exported:?}"
    );
    assert!(!dir.path().join("data/data/cache/compactions").exists());

    // Reopen both the store and engine. A second switch must use the committed
    // portable summary, not a cached in-memory reply or the older native cut.
    drop(engine);
    drop(store);
    let paths = RuntimePaths::new(dir.path().join("data")).unwrap();
    let store = SessionStore::new(paths.open_database().unwrap());
    let engine = make_engine(&paths, &store, providers);
    let next = "Continue on Chat after restart";
    let request = submit(&store, &id, dir.path(), "deepseek", "deepseek-chat", next);
    let events = drain_turn(engine.send_message(request).await.unwrap()).await;
    assert!(!events
        .iter()
        .any(|event| matches!(event, EngineEvent::CompactionNotice(_))));
    let recorded = calls.lock().unwrap().clone();
    assert_eq!(recorded.len(), 4, "{recorded:?}");
    let turn = &recorded[3];
    assert_eq!(turn.endpoint, "chat/completions");
    assert!(!turn.is_compaction);
    assert_portable(&turn.body["messages"], next);
    assert!(turn.body["messages"].to_string().contains(prompt));
    server.abort();
}

#[tokio::test]
async fn gpt_native_compaction_with_followup_then_switch_to_deepseek_chat_completions() {
    let f = fixture(SourceReply::Success).await;
    f.store
        .append(&f.id, "user", "Followup after compact")
        .unwrap();
    let covered = f
        .store
        .append(&f.id, "assistant", "Followup GPT reply")
        .unwrap();
    let prompt = "Now answer in DeepSeek Chat";
    let request = submit(
        &f.store,
        &f.id,
        f.dir.path(),
        "deepseek",
        "deepseek-chat",
        prompt,
    );
    let events = drain_turn(f.engine.send_message(request).await.unwrap()).await;
    assert!(events.iter().any(|event| matches!(event,EngineEvent::CompactionNotice(msg) if msg.starts_with("Model handoff completed") && msg.contains("gpt-6-astra") && msg.contains("deepseek-chat"))));
    assert_coverage(&f, &covered);
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 3, "{calls:?}");
    let source = source_input(&calls);
    assert!(source.contains("Followup after compact"), "{source}");
    assert!(source.contains("Followup GPT reply"), "{source}");
    assert!(!source.contains(prompt), "{source}");
    let turn = &calls[2];
    assert_eq!(turn.endpoint, "chat/completions");
    assert!(!turn.is_compaction);
    assert_eq!(turn.body["model"], "deepseek-chat");
    assert_portable(&turn.body["messages"], prompt);
    f.server.abort();
}

#[tokio::test]
async fn manual_compact_after_switching_from_gpt_native_to_deepseek_succeeds() {
    let f = fixture(SourceReply::Success).await;
    f.store.append(&f.id, "user", "Work after compact").unwrap();
    let covered = f.store.append(&f.id, "assistant", "Work result").unwrap();
    let result = compaction::compact(
        &f.engine,
        &f.store.db,
        &f.id,
        "deepseek",
        "deepseek-chat",
        "Keep post-switch summary",
    )
    .await
    .unwrap();
    assert!(!result.message_id.is_empty());
    assert_eq!(result.summary.as_deref(), Some(PORTABLE));
    assert_coverage(&f, &covered);
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let source = source_input(&calls);
    for expected in [
        "Work after compact",
        "Work result",
        "Summary focus requested by the user:",
        "Keep post-switch summary",
    ] {
        assert!(source.contains(expected), "missing {expected}: {source}");
    }
    let replay = json!(f.store.model_history(&f.id, &ApiFormat::OpenAI).unwrap()).to_string();
    assert!(replay.contains(PORTABLE), "{replay}");
    assert!(!replay.contains("opaque exact content"), "{replay}");
    assert!(!replay.contains("Work result"), "{replay}");
    f.server.abort();
}

#[tokio::test]
async fn cancelling_source_handoff_keeps_native_window_and_never_starts_fallback() {
    let arrived = Arc::new(Notify::new());
    let f = fixture(SourceReply::Wait(arrived.clone())).await;
    let request = submit(
        &f.store,
        &f.id,
        f.dir.path(),
        "deepseek",
        "deepseek-chat",
        "Cancel this switch",
    );
    let before = f.store.model_history(&f.id, &ApiFormat::OpenAI).unwrap();
    let mut handoff = Box::pin(f.engine.send_message(request));
    tokio::select! {
        _ = &mut handoff => panic!("handoff ended before the stalled source replied"),
        result = tokio::time::timeout(Duration::from_secs(10), arrived.notified()) => result.expect("no handoff request"),
    }
    drop(handoff);
    assert_eq!(
        f.store.model_history(&f.id, &ApiFormat::OpenAI).unwrap(),
        before
    );
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 2, "{calls:?}");
    source_input(&calls);
    f.server.abort();
}

#[tokio::test]
async fn source_auth_failure_cannot_replay_raw_history_to_another_provider_in_bypass() {
    let f = fixture(SourceReply::Unauthorized).await;
    f.engine.set_permission_host_available(false);
    let request = submit(
        &f.store,
        &f.id,
        f.dir.path(),
        "deepseek",
        "deepseek-chat",
        "Do not send original history",
    );
    let before = f.store.model_history(&f.id, &ApiFormat::OpenAI).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(10), f.engine.send_message(request))
        .await
        .expect("unattended handoff must not wait for confirmation");
    let error = result
        .err()
        .expect("cross-provider fallback requires explicit approval");
    let message = format!("{error:#}");
    assert!(
        message.contains("requires confirmation") && message.contains("/compact"),
        "{message}"
    );
    assert_eq!(
        f.store.model_history(&f.id, &ApiFormat::OpenAI).unwrap(),
        before
    );
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 2, "{calls:?}");
    source_input(&calls);
    f.server.abort();
}

#[tokio::test]
async fn lone_native_window_allows_manual_handoff_but_not_repeated_same_model_compaction() {
    let f = fixture(SourceReply::Success).await;
    let error = compaction::compact(&f.engine, &f.store.db, &f.id, "gateway", "gpt-6-astra", "")
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Not enough messages"));
    let result = compaction::compact(
        &f.engine,
        &f.store.db,
        &f.id,
        "deepseek",
        "deepseek-chat",
        "",
    )
    .await
    .unwrap();
    assert_eq!(result.summary.as_deref(), Some(PORTABLE));
    assert_coverage(&f, &f.boundary);
    source_input(&f.calls.lock().unwrap());
    f.server.abort();
}

#[tokio::test]
async fn target_window_caps_the_source_summary_and_preserves_unpersisted_input() {
    check_target_summary_budget(32_000).await;
}

#[tokio::test]
async fn target_window_reserves_only_the_output_the_target_can_generate() {
    // The host asks for 4096 tokens, but this target can only send 1024.
    check_target_summary_budget(1024).await;
}

async fn check_target_summary_budget(target_max: u32) {
    let mut f = fixture(SourceReply::Success).await;
    // Fit the full tool catalog and a 4096-token reply, but not the issuer's
    // entire 32k output allowance.
    let window = 40_000;
    f.providers[0].models[0].max_tokens = Some(32000);
    f.providers[1].models[0].context_window = Some(window);
    f.providers[1].models[0].max_tokens = Some(target_max);
    let paths = RuntimePaths::new(f.dir.path().join("data")).unwrap();
    let engine = make_engine(&paths, &f.store, f.providers.clone());
    let prompt = "In-memory prompt for the smaller target";
    let mut messages = f.store.model_history(&f.id, &ApiFormat::OpenAI).unwrap();
    messages.push(json!({"role":"user", "content":prompt}));
    let request = serde_json::from_value(json!({
        "conversation_id": f.id, "messages": messages, "model":"deepseek-chat",
        "provider_id":"deepseek", "workspace_path":f.dir.path(), "max_tokens": 4096
    }))
    .unwrap();
    drain_turn(engine.send_message(request).await.unwrap()).await;
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1].body["model"], "gpt-6-astra");
    let budget = calls[1].body["max_output_tokens"].as_u64().unwrap();
    assert!(!calls[1].body.to_string().contains(prompt));
    assert_portable(&calls[2].body["messages"], prompt);
    // Reconstruct the prefix from the actual target request, including the
    // pending input, without counting the generated summary a second time.
    let body = serde_json::from_str(&calls[2].body.to_string().replace(PORTABLE, "")).unwrap();
    let prefix = ContextUsage::from_body("openai-completions", &body, Some(window), 4096);
    let output = prefix.sent_output_reserve.unwrap();
    assert_eq!(output, u64::from(target_max.min(4096)));
    assert!(budget >= 512, "{budget}");
    assert_eq!(
        prefix.text_subtotal() + budget + output + 1024,
        u64::from(window),
        "{prefix:?}, handoff budget {budget}"
    );
    f.server.abort();
}

#[tokio::test]
async fn handoff_fits_the_first_target_turn_when_output_would_exhaust_its_window() {
    let mut f = fixture(SourceReply::Success).await;
    let window = 40_000;
    f.providers[1].models[0].context_window = Some(window);
    let paths = RuntimePaths::new(f.dir.path().join("data")).unwrap();
    let engine = make_engine(&paths, &f.store, f.providers.clone());
    let prompt = "A regular host turn after handoff";
    let mut request = submit(
        &f.store,
        &f.id,
        f.dir.path(),
        "deepseek",
        "deepseek-chat",
        prompt,
    );
    request.max_tokens = Some(32_000);
    drain_turn(engine.send_message(request).await.unwrap()).await;
    // A host can also resume from model_history without a boundary ID.
    let mut resumed = submit(
        &f.store,
        &f.id,
        f.dir.path(),
        "deepseek",
        "deepseek-chat",
        "Resume the smaller target",
    );
    resumed.max_tokens = Some(32_000);
    drain_turn(engine.send_message(resumed).await.unwrap()).await;
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    for call in &calls[2..] {
        assert!(!call.is_compaction);
        assert_portable(&call.body["messages"], prompt);
        let usage = deepseek_code_core::native_engine::request_context::ContextUsage::from_body(
            "openai-completions",
            &call.body,
            Some(window),
            32_000,
        );
        let output = usage.sent_output_reserve.unwrap();
        assert!((4096..=32_000).contains(&output), "{usage:?}");
        assert!(
            usage.text_subtotal() + output <= u64::from(window),
            "{usage:?}"
        );
    }
    f.server.abort();
}

#[tokio::test]
async fn inadequate_target_budget_stops_before_contacting_either_model() {
    let mut f = fixture(SourceReply::Success).await;
    f.providers[1].models[0].context_window = Some(1024);
    let paths = RuntimePaths::new(f.dir.path().join("data")).unwrap();
    let engine = make_engine(&paths, &f.store, f.providers.clone());
    let request = submit(
        &f.store,
        &f.id,
        f.dir.path(),
        "deepseek",
        "deepseek-chat",
        "No room",
    );
    let before = f.store.model_history(&f.id, &ApiFormat::OpenAI).unwrap();
    let error = engine
        .send_message(request)
        .await
        .err()
        .expect("no target budget");
    assert!(error.to_string().contains("insufficient room"), "{error:#}");
    assert_eq!(f.calls.lock().unwrap().len(), 1);
    assert_eq!(
        f.store.model_history(&f.id, &ApiFormat::OpenAI).unwrap(),
        before
    );
    f.server.abort();
}

#[tokio::test]
async fn same_endpoint_source_auth_failure_uses_readable_history_without_the_new_prompt() {
    let f = fixture(SourceReply::Unauthorized).await;
    let prompt = "Only execute this after fallback";
    let request = submit(
        &f.store,
        &f.id,
        f.dir.path(),
        "gateway",
        "deepseek-v4.1-flash",
        prompt,
    );
    let events = drain_turn(f.engine.send_message(request).await.unwrap()).await;
    assert!(events.iter().any(|event| matches!(event, EngineEvent::CompactionNotice(text)
        if text.contains("fallback: authentication failed") && text.contains("Summary generated by deepseek-v4.1-flash"))));
    let calls = f.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert!(calls[2].is_compaction);
    assert_eq!(calls[2].body["model"], "deepseek-v4.1-flash");
    let replay = calls[2].body["input"].to_string();
    assert!(replay.contains("Tests remain pending"));
    assert!(!replay.contains(prompt) && !replay.contains("encrypted_content"));
    let turn = calls[3].body["input"].to_string();
    assert_eq!(turn.matches(prompt).count(), 1);
    assert!(turn.contains("TARGET_REPLAY") && !turn.contains("Tests remain pending"));
    f.server.abort();
}

#[tokio::test]
async fn handoff_cannot_commit_when_transcript_changes_during_generation() {
    let arrived = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let f = fixture(SourceReply::Pause(arrived.clone(), resume.clone())).await;
    let request = submit(
        &f.store,
        &f.id,
        f.dir.path(),
        "deepseek",
        "deepseek-chat",
        "Wait for edit",
    );
    let (result, ()) = tokio::join!(f.engine.send_message(request), async {
        tokio::time::timeout(Duration::from_secs(10), arrived.notified())
            .await
            .unwrap();
        f.store.append(&f.id, "user", "Concurrent input").unwrap();
        resume.notify_one();
    });
    let error = result.err().expect("must reject stale summary");
    assert!(
        format!("{error:#}").contains("Session changed during cross-model compaction"),
        "{error:#}"
    );
    let after = json!(f.store.model_history(&f.id, &ApiFormat::OpenAI).unwrap()).to_string();
    assert!(after.contains("Concurrent input") && after.contains("opaque exact content"));
    assert!(!after.contains(PORTABLE));
    assert_eq!(f.calls.lock().unwrap().len(), 2);
    f.server.abort();
}

#[tokio::test]
async fn changed_endpoint_for_the_same_provider_cannot_receive_the_window_or_history() {
    let mut f = fixture(SourceReply::Success).await;
    f.providers[0].base_url = f.providers[1].base_url.clone();
    let paths = RuntimePaths::new(f.dir.path().join("data")).unwrap();
    let engine = make_engine(&paths, &f.store, f.providers.clone());
    let request = submit(
        &f.store,
        &f.id,
        f.dir.path(),
        "gateway",
        "deepseek-v4.1-flash",
        "New endpoint",
    );
    let error = engine
        .send_message(request)
        .await
        .err()
        .expect("unapproved replay");
    let message = format!("{error:#}");
    for field in [
        "source unavailable",
        "requires confirmation",
        "tokens",
        "/compact",
    ] {
        assert!(message.contains(field), "{message}");
    }
    assert!(!message.contains("http://"));
    assert_eq!(f.calls.lock().unwrap().len(), 1);
    f.server.abort();
}

#[tokio::test]
async fn source_that_cannot_fit_its_window_falls_back_to_bounded_target_fragments() {
    let mut f = fixture(SourceReply::Success).await;
    let window = 40_000;
    f.providers[0].models[0].context_window = Some(1024);
    f.providers[0].models[1].context_window = Some(window);
    let paths = RuntimePaths::new(f.dir.path().join("data")).unwrap();
    let engine = make_engine(&paths, &f.store, f.providers.clone());
    f.store.append(&f.id, "user", "Additional context").unwrap();
    f.store
        .append(&f.id, "assistant", &"w".repeat(135_000))
        .unwrap();
    let prompt = "New input outside the fragments";
    let request = submit(
        &f.store,
        &f.id,
        f.dir.path(),
        "gateway",
        "deepseek-v4.1-flash",
        prompt,
    );
    let events = drain_turn(engine.send_message(request).await.unwrap()).await;
    assert!(events
        .iter()
        .any(|event| matches!(event, EngineEvent::CompactionNotice(text)
        if text.contains("fallback: source context limit reached"))));
    let calls = f.calls.lock().unwrap();
    let summaries = &calls[1..calls.len() - 1];
    assert!(
        summaries.len() >= 3,
        "expected fragments and a final summary"
    );
    for call in summaries {
        assert!(call.is_compaction);
        assert_eq!(call.body["model"], "deepseek-v4.1-flash");
        let input = call.body["input"].to_string();
        assert!(!input.contains(prompt) && !input.contains("encrypted_content"));
        let sent = call.body["max_output_tokens"].as_u64().unwrap();
        assert!((1..=8192).contains(&sent), "{sent}");
        let usage =
            ContextUsage::from_body("openai-responses", &call.body, Some(window), sent as u32);
        assert!(
            usage.text_subtotal() + sent <= u64::from(window),
            "{usage:?}"
        );
    }
    let turn = calls.last().unwrap();
    assert!(!turn.is_compaction);
    let input = turn.body["input"].to_string();
    assert_eq!(input.matches(prompt).count(), 1);
    assert_eq!(input.matches("TARGET_REPLAY").count(), 1);
    let usage = ContextUsage::from_body("openai-responses", &turn.body, Some(window), 8192);
    let output = usage.sent_output_reserve.unwrap();
    assert!((4096..=8192).contains(&output), "{usage:?}");
    assert!(
        usage.text_subtotal() + output <= u64::from(window),
        "{usage:?}"
    );
    f.server.abort();
}
