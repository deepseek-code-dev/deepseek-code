//! Persist the complete opaque Responses compact window without converting it to text.
use super::*;
use crate::native_engine::{
    openai_client::OpenAIMessage,
    provider_manager::{ApiFormat, ResolvedProvider},
    provider_runtime,
};
use rusqlite::OptionalExtension;
use std::{
    collections::HashSet,
    sync::{Mutex, OnceLock},
    time::Duration,
};

mod pruning;
pub(crate) use pruning::{typed_inputs, PRUNING_PURPOSE};

fn unsupported_compact_endpoints() -> &'static Mutex<HashSet<String>> {
    static ENDPOINTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    ENDPOINTS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn is_compact_endpoint_unsupported(url: &str) -> bool {
    unsupported_compact_endpoints()
        .lock()
        .is_ok_and(|set| set.contains(url))
}

fn mark_compact_endpoint_unsupported(url: &str) {
    if let Ok(mut set) = unsupported_compact_endpoints().lock() {
        set.insert(url.to_owned());
    }
}

pub(crate) fn key(message: &str) -> String {
    format!("compaction.native.{message}")
}

pub(crate) fn load(conn: &rusqlite::Connection, message: &str) -> Result<Option<Value>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM deepseek_code_peripheral_settings WHERE key=?1",
            [key(message)],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|raw| serde_json::from_str(&raw).map_err(Into::into))
        .transpose()
}

pub(crate) fn supports(provider: &ResolvedProvider) -> bool {
    let eligible = provider
        .model
        .id
        .rsplit('/')
        .next()
        .is_some_and(|id| id.starts_with("gpt-") || id.starts_with("chatgpt-"))
        && compact_transport(provider);
    if !eligible {
        return false;
    }
    if let Ok((url, _)) = provider_runtime::compact_endpoint(provider) {
        if is_compact_endpoint_unsupported(url.as_str()) {
            return false;
        }
    }
    true
}

fn compact_transport(provider: &ResolvedProvider) -> bool {
    matches!(provider.provider.api_format, ApiFormat::OpenAI)
        && provider.provider.builtin_id.is_some()
        && provider_runtime::resolved_transport(provider).is_ok_and(|(protocol, _)| {
            matches!(protocol, "openai-responses" | "openai-codex-responses")
        })
}

/// A Checkpoint session alternates between two models, and an opaque window is
/// readable only by the one that made it, so there the history stays text.
pub(crate) fn supports_session(
    shard: &crate::db::session_store::SessionDb,
    provider: &ResolvedProvider,
) -> Result<bool> {
    Ok(supports(provider) && !crate::super_agent::role::load(shard, shard.id())?.is_supervisor())
}

/// Whether the saved window cannot be used for requests to this provider.
pub(crate) fn unusable(
    shard: &crate::db::session_store::SessionDb,
    native: &Value,
    provider: &ResolvedProvider,
) -> Result<bool> {
    Ok(!matches_provider(native, provider)
        || crate::super_agent::role::load(shard, shard.id())?.is_supervisor())
}

pub(crate) fn matches_provider(native: &Value, provider: &ResolvedProvider) -> bool {
    compact_transport(provider)
        && native["provider"] == provider.provider.id
        && native["base_url"] == provider.provider.base_url.trim_end_matches('/')
        && native["model"] == provider.model.id
}

pub(crate) fn has_foreign_window(messages: &[Value], provider: &ResolvedProvider) -> bool {
    messages.iter().any(|message| {
        message
            .get("provider_content")
            .filter(|value| value["compaction"] == true)
            .is_some_and(|native| !matches_provider(native, provider))
    })
}

pub(crate) fn validate_history(messages: &[Value], provider: &ResolvedProvider) -> Result<()> {
    if has_foreign_window(messages, provider) {
        anyhow::bail!(
            "This session contains an opaque Responses compact window for another provider/model. Switch back to its original provider/model or branch from before compaction; the original transcript is retained."
        );
    }
    Ok(())
}

/// Only the native endpoint is being replaced. Authentication, billing, local
/// validation and storage errors must keep their original disposition.
pub(crate) async fn with_summary_fallback<T>(
    native: Result<T>,
    summary: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    use crate::performance::{find_failure, ErrorClass};
    let error = match native {
        Ok(result) => return Ok(result),
        Err(error) => error,
    };
    let eligible = find_failure(&error).is_some_and(|failure| {
        matches!(
            failure.class(),
            ErrorClass::Transient | ErrorClass::RateLimit
        ) || matches!(failure.status(), Some(400 | 404 | 405 | 413))
    });
    if !eligible {
        return Err(error);
    }
    tracing::warn!(
        "Native compaction failed, trying summary compaction on the same provider: {error:#}"
    );
    summary.await.map_err(|summary| {
        let reason = |error: &anyhow::Error| match find_failure(error).and_then(|f| f.status()) {
            Some(status) => format!("HTTP {status}"),
            None => format!("{error:#}"),
        };
        let message = format!(
            "Native compaction failed ({}); summary compaction failed ({})",
            reason(&error),
            reason(&summary)
        );
        summary.context(message)
    })
}

pub(crate) async fn generate(
    history: &[Value],
    typed: pruning::TypedInputs,
    id: &str,
    provider: &ResolvedProvider,
    instructions: &str,
    root: Option<&std::path::Path>,
    options: crate::native_engine::request_options::RequestOptions,
) -> Result<GeneratedSummary> {
    use serde::Deserialize;
    let messages = history
        .iter()
        .filter(|row| row["origin"] != "memory_change")
        .map(OpenAIMessage::deserialize)
        .collect::<serde_json::Result<Vec<_>>>()?;
    generate_messages_with_options(
        provider,
        options.compaction("native"),
        messages,
        pruning::input_spans(history, typed),
        instructions,
        Some(id),
        root,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn generate_messages(
    provider: &ResolvedProvider,
    session: Option<&str>,
    messages: Vec<OpenAIMessage>,
    instructions: &str,
) -> Result<GeneratedSummary> {
    generate_messages_with_options(
        provider,
        crate::native_engine::request_options::RequestOptions::for_session(session)
            .compaction("native"),
        messages,
        Vec::new(),
        instructions,
        session,
        None,
    )
    .await
}

pub(crate) async fn generate_messages_with_options(
    provider: &ResolvedProvider,
    options: crate::native_engine::request_options::RequestOptions,
    messages: Vec<OpenAIMessage>,
    spans: pruning::InputSpans,
    instructions: &str,
    session: Option<&str>,
    root: Option<&std::path::Path>,
) -> Result<GeneratedSummary> {
    use crate::performance::{ErrorClass, RequestFailure, RequestStage};

    let provider = &provider.current()?;
    let _progress = session.and_then(|id| {
        crate::services::hook_progress::Running::start(
            id,
            Some(&format!("Compacting: {} · native compaction", provider.model.id)),
        )
    });
    let previous_window = messages
        .iter()
        .filter_map(|m| m.provider_content.as_ref())
        .find(|v| v["compaction"] == true)
        .cloned();
    let body = provider_runtime::compaction_request(provider, messages, instructions, session)?;
    let original = body["input"].clone();
    let (protocol, _) = provider_runtime::resolved_transport(provider)?;
    let body = crate::media::expand(body, &provider.model, protocol).await;
    let (url, headers) = provider_runtime::compact_endpoint(provider)?;
    let mut options = options;
    let previous_pruning = previous_window
        .as_ref()
        .and_then(|window| window.get(pruning::CACHE))
        .cloned();
    let capture =
        crate::native_engine::request_options::CompactionWire::new(previous_window.map(Into::into));
    options.compaction_wire = Some(capture.clone());
    let mut metrics = crate::native_engine::side_metrics::SideMetrics::start(
        &mut options,
        provider,
        "openai-responses-compact",
    )?;
    let identity = crate::native_engine::request_identity::RequestIdentity::for_explicit(
        provider,
        "compaction",
        session,
        options
            .recording
            .as_ref()
            .and_then(|context| context.parent_session_id.as_deref()),
        options.model_request_id.as_deref(),
    );
    // Only a short transport failure before response headers warrants a replay.
    // The general backoff policy would also retry HTTP 429 and 5xx responses.
    let mut attempt = 1;
    let (response, sent) = loop {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(600))
            .connect_timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        let request = client
            .post(url.clone())
            .headers(headers.clone())
            .headers(options.headers(provider)?)
            .headers(identity.headers())
            .json(&body);
        let sent = tokio::time::Instant::now();
        let error = match crate::native_engine::request_recording::send(
            request,
            &options,
            provider,
            "openai-responses-compact",
            false,
        )
        .await
        {
            Ok(response) => break (response, sent),
            Err(error) => error,
        };
        let elapsed = sent.elapsed();
        let failure = RequestFailure::from_error(&error, attempt);
        let skip = if attempt != 1 {
            Some("attempt_limit")
        } else if elapsed > Duration::from_secs(120) {
            Some("retry_window_elapsed")
        } else if failure.status().is_some() {
            Some("http_status")
        } else if failure.class() != ErrorClass::Transient {
            Some("not_transient")
        } else if !matches!(failure.stage(), RequestStage::Connect | RequestStage::Send) {
            Some("not_connect_or_send")
        } else {
            None
        };
        record_failure(&options, &error, &failure, elapsed, attempt, skip);
        if skip.is_some() {
            return Err(failure).context("Native compaction gateway request failed");
        }
        attempt += 1;
    };
    if matches!(response.status().as_u16(), 404 | 405) {
        mark_compact_endpoint_unsupported(url.as_str());
    }
    let bytes = read_compact_response(response)
        .await
        .map_err(|error| {
            let failure = RequestFailure::from_error(&error, attempt);
            let reason = if failure.status().is_some() {
                "http_status"
            } else {
                "response_started"
            };
            record_failure(
                &options,
                &error,
                &failure,
                sent.elapsed(),
                attempt,
                Some(reason),
            );
            failure
        })
        .context("Native compaction gateway request failed")?;
    let result: Value = serde_json::from_slice(&bytes).context("Invalid native compaction JSON")?;
    if let Some(metrics) = &mut metrics {
        metrics.observe_usage(&result["usage"]);
    }
    ensure!(
        result["object"] == "response.compaction",
        "Gateway did not return a native response.compaction result"
    );
    let mut items = result["output"]
        .as_array()
        .context("Native compaction output must be an array")?
        .clone();
    restore_media(&original, &body["input"], &mut items);
    ensure!(
        items.iter().any(|v| v["type"] == "compaction"
            && v["encrypted_content"]
                .as_str()
                .is_some_and(|s| !s.is_empty())),
        "Native compaction output has no encrypted compaction item"
    );
    if let Some(metrics) = metrics {
        metrics.finish("compact", "completed")?;
    }
    let mut native = json!({"api":"openai-responses","compaction":true,"usage":result["usage"],
            "provider":provider.provider.id,"base_url":provider.provider.base_url.trim_end_matches('/'),"model":provider.model.id});
    native["items"] = Value::Array(items);
    if let Some(spans) = pruning::prune(
        provider,
        options,
        &original,
        &mut native,
        spans,
        previous_pruning,
    )
    .await
    {
        native[pruning::SPANS] = json!(spans);
    }
    crate::native_engine::tool_loop::seal_native_window(
        &mut native,
        root,
        session.unwrap_or_default(),
    );
    Ok(GeneratedSummary {
        text: "Native Responses compaction completed. The encrypted context is saved and will be restored for this provider/model. Earlier messages remain in session history.".into(),
        input: capture.input(result["usage"]["input_tokens"].as_u64()),
        native: Some(native),
    })
}

fn record_failure(
    options: &crate::native_engine::request_options::RequestOptions,
    error: &anyhow::Error,
    failure: &crate::performance::RequestFailure,
    elapsed: Duration,
    attempt: u32,
    skip: Option<&str>,
) {
    let timeout = error
        .downcast_ref::<reqwest::Error>()
        .is_some_and(reqwest::Error::is_timeout);
    let diagnostic = json!({
        "attempt": attempt, "elapsed_ms": elapsed.as_millis() as u64,
        "stage": failure.stage().as_str(), "class": failure.class().as_str(),
        "http_status": failure.status(), "timeout": timeout, "retry": skip.is_none(),
        "reason": skip.unwrap_or("early_transient_transport"),
    });
    tracing::warn!(%diagnostic, "Native compaction request failed");
    if let Some((_, progress)) = &options.compaction_record {
        progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .native_failures
            .push(diagnostic);
    }
}

async fn read_compact_response(response: reqwest::Response) -> Result<Vec<u8>> {
    let mut response = crate::performance::checked_response(response).await?;
    const LIMIT: usize = 32 * 1024 * 1024;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= LIMIT,
            "Native compaction response exceeds 32 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

// Retain references, not the wire bytes echoed by the compact endpoint.
fn restore_media(original: &Value, projected: &Value, items: &mut [Value]) {
    for (source, sent) in original
        .as_array()
        .into_iter()
        .flatten()
        .zip(projected.as_array().into_iter().flatten())
    {
        if source == sent {
            continue;
        }
        for item in &mut *items {
            if sent["role"] == "user"
                && item["role"] == "user"
                && item["content"] == sent["content"]
            {
                item["content"] = source["content"].clone();
            } else if sent["type"] == "function_call_output"
                && item["type"] == "function_call_output"
                && item["call_id"] == sent["call_id"]
            {
                // Restore the complete original call result, including its
                // call ID and references, not a provider's projected copy.
                item.clone_from(source);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_compaction_replaces_echoed_parts_with_durable_references() {
        let original = json!([{"role":"user","content":[{"type":"input_text","text":"[[dc-media:ref]]"}]},{"type":"function_call_output","call_id":"c","output":"[[dc-media:ref]]"}]);
        let media = json!([{"type":"input_audio","audio_url":"data:audio/wav;base64,AAEC"}]);
        let sent = json!([{"role":"user","content":media},{"type":"function_call_output","call_id":"c","output":media}]);
        let mut output = sent.as_array().unwrap().clone();
        output.push(json!({"type":"compaction","encrypted_content":"opaque"}));
        restore_media(&original, &sent, &mut output);
        assert_eq!(output[..2], original.as_array().unwrap()[..]);
        assert_eq!(output[2]["encrypted_content"], "opaque");
    }

    #[test]
    fn native_compaction_commit_is_atomic_and_rejects_changed_history() {
        for conflict in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let paths = crate::runtime::RuntimePaths::new(temp.path().join("data")).unwrap();
            let store = crate::runtime::SessionStore::new(paths.open_database().unwrap());
            let id = store.create(temp.path(), "model", "provider").unwrap();
            store.append(&id, "user", "Task").unwrap();
            store.append(&id, "assistant", "Pending").unwrap();
            let prepared = prepare(&store.db, &id).unwrap();
            if conflict {
                store.append(&id, "user", "New instruction").unwrap();
            } else {
                store.db.fixture_shard(&id, |conn| conn.execute_batch("CREATE TRIGGER fail_native BEFORE UPDATE ON deepseek_code_compaction_state BEGIN SELECT RAISE(ABORT, 'failure'); END;")).unwrap().unwrap();
            }
            let before = store.history(&id).unwrap();
            let summary = GeneratedSummary {
                input: Default::default(),
                text: "Native context".into(),
                native: Some(json!({"items":[{"type":"compaction","encrypted_content":"opaque"}]})),
            };
            assert!(commit_with_context(&store.db, prepared, &summary, None).is_err());
            assert_eq!(store.history(&id).unwrap(), before);
            let count = store
                .db
                .fixture_shard(&id, |conn| {
                    conn.query_row("SELECT COUNT(*) FROM deepseek_code_native_boundaries", [], |r| {
                        r.get::<_, i64>(0)
                    })
                })
                .unwrap()
                .unwrap();
            assert_eq!(count, 0);
        }
    }
}
