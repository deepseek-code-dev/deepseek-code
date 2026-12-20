//! Usage of the requests beside a conversation's own steps: compaction, page
//! summaries, titles, suggestions, permission checks and prompt hooks. None has
//! an assistant segment, so attach the numbers to the latest history row and
//! keep the HTTP request ID for recording.
use super::{provider_manager::ResolvedProvider, request_options::RequestOptions};
use crate::db::session_store::SessionDb;
use anyhow::Result;
use serde_json::{json, Value};

#[derive(Clone)]
pub(crate) struct MetricsStore(pub SessionDb);

impl std::fmt::Debug for MetricsStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("MetricsStore").field(&self.0.id()).finish()
    }
}

pub(crate) struct SideMetrics {
    store: SessionDb,
    snapshot: Value,
    message: String,
    required: bool,
    clock: std::time::Instant,
}

/// The stored status for a finish reason.
pub(crate) fn completed(reason: &str) -> &'static str {
    match reason {
        "stop" | "end_turn" | "stop_sequence" | "tool_calls" | "tool_use" => "completed",
        _ => "incomplete",
    }
}

impl SideMetrics {
    /// Only compaction depends on its own accounting. Any other request goes on
    /// without it when the store cannot take the row.
    pub(crate) fn start(
        options: &mut RequestOptions,
        provider: &ResolvedProvider,
        api: &str,
    ) -> Result<Option<Self>> {
        let Some(MetricsStore(store)) = options.side_metrics.clone() else {
            return Ok(None);
        };
        let required = options.compaction_stage.is_some();
        let id = uuid::Uuid::new_v4().to_string();
        options.model_request_id = Some(id.clone());
        let snapshot = json!({
            "id":id, "providerId":provider.provider.id, "model":provider.model.id,
            "apiFormat":api, "startedAt":chrono::Utc::now().timestamp_millis(), "status":"started"
        });
        let metadata = if required {
            json!({
                "kind": "compaction",
                "stage": options.compaction_stage,
                "label": options.compaction_label,
            })
        } else {
            json!({"kind": options.purpose})
        };
        let message = match store.write(|w| w.start_side_metrics(&snapshot, &metadata)) {
            Err(error) if !required => {
                tracing::warn!(%error, purpose = %options.purpose, "Could not record a side request");
                None
            }
            message => message?,
        };
        Ok(message.map(|message| Self {
            store,
            snapshot,
            message,
            required,
            clock: std::time::Instant::now(),
        }))
    }

    /// Finish a request whose whole response is at hand.
    pub(crate) fn finish_response(mut self, usage: Option<&Value>, reason: Option<&str>) {
        if let Some(usage) = usage {
            self.observe_usage(usage);
        }
        let reason = reason.unwrap_or_default();
        // Failures here never reach the request: `finish` only reports them.
        let _ = self.finish(reason, completed(reason));
    }

    pub(crate) fn observe_usage(&mut self, usage: &Value) {
        let (raw, tokens) = crate::request_usage::RequestTokens::from_report(
            self.snapshot["apiFormat"].as_str().unwrap_or_default(),
            usage,
        );
        self.record(raw, tokens);
    }

    pub(crate) fn record(&mut self, raw: &Value, tokens: crate::request_usage::RequestTokens) {
        let snapshot = &mut self.snapshot;
        snapshot["reasoningTokens"] = json!(tokens.reasoning);
        snapshot["contentTokens"] = json!(tokens.content);
        snapshot["normalizedUsage"] = json!(tokens);
        snapshot["inputTokens"] = json!(tokens.input_including_cache());
        snapshot["cacheReadTokens"] = json!(tokens.cache_read);
        snapshot["cacheWriteTokens"] = json!(tokens.cache_write);
        snapshot["outputTokens"] = json!(tokens.output);
        snapshot["totalTokens"] = json!(tokens.total());
        snapshot["usage"] = raw.clone();
    }

    pub(crate) fn finish(mut self, reason: &str, status: &str) -> Result<()> {
        self.snapshot["finishReason"] = json!(reason);
        let saved = self.end(status);
        if self.required {
            return saved;
        }
        if let Err(error) = saved {
            tracing::warn!(%error, "Could not finalize side request metrics");
        }
        Ok(())
    }

    fn end(&mut self, status: &str) -> Result<()> {
        self.snapshot["status"] = json!(status);
        self.snapshot["endedAt"] = json!(chrono::Utc::now().timestamp_millis());
        self.snapshot["totalDurationMs"] = json!(self.clock.elapsed().as_millis() as u64);
        self.store
            .write(|w| w.finish_side_metrics(&self.message, &self.snapshot))
    }
}

impl Drop for SideMetrics {
    fn drop(&mut self) {
        // Cancellation or transport failure can end the operation before a
        // provider reports usage. Leave both counters nullable.
        if self.snapshot["status"] == "started" {
            if let Err(error) = self.end("incomplete") {
                tracing::warn!(%error, "Could not finalize side request metrics");
            }
        }
    }
}
