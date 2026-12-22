//! Explicit metadata for one model operation, including all its transport retries.
use super::provider_manager::ResolvedProvider;
use crate::request_usage::UsageTotals;
use reqwest::header::{HeaderMap, HeaderValue};
use std::sync::{Arc, Mutex};

/// Only these classifications may be shown in the UI or persisted. Transport
/// errors can include credentials, provider response bodies and request URLs.
#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HandoffFallback {
    Unavailable,
    Authentication,
    Quota,
    ContextLimit,
    Unsupported,
    Failed,
}

impl HandoffFallback {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "source unavailable",
            Self::Authentication => "authentication failed",
            Self::Quota => "quota exceeded",
            Self::ContextLimit => "source context limit reached",
            Self::Unsupported => "source summary unsupported",
            Self::Failed => "source summary failed",
        }
    }
}

/// One route of a handoff. Cloned options share counters for that route, not
/// those of another provider chosen after a failure.
#[derive(Debug)]
pub(crate) struct Handoff {
    source_provider: String,
    source_model: String,
    target_provider: String,
    target_model: String,
    fallback: Option<HandoffFallback>,
    pub(super) usage: Mutex<UsageTotals>,
}

impl Handoff {
    pub(super) fn metadata(&self, actual: Option<&ResolvedProvider>) -> serde_json::Value {
        let (provider, model) = match actual {
            Some(p) => (&p.provider.id, &p.model.id),
            None if self.fallback.is_some() => (&self.target_provider, &self.target_model),
            None => (&self.source_provider, &self.source_model),
        };
        serde_json::json!({
            "reason": "incompatible_native_window",
            "source_provider": self.source_provider,
            "source_model": self.source_model,
            "target_provider": self.target_provider,
            "target_model": self.target_model,
            "summary_provider": provider,
            "summary_model": model,
            "fallback_reason": self.fallback,
        })
    }
}

/// Input evidence for one logical compact POST, including transport retries.
#[derive(Clone, Debug, Default)]
pub(crate) struct CompactionWire {
    native_window: Option<std::sync::Arc<serde_json::Value>>,
    estimate: std::sync::Arc<std::sync::Mutex<Option<u64>>>,
}

impl CompactionWire {
    pub(crate) fn new(native_window: Option<std::sync::Arc<serde_json::Value>>) -> Self {
        Self {
            native_window,
            ..Self::default()
        }
    }

    pub(crate) fn observe(&self, api: &str, request: &reqwest::Request) {
        let api = if api == "openai-responses-compact" {
            "openai-responses"
        } else {
            api
        };
        let estimate = request
            .body()
            .and_then(reqwest::Body::as_bytes)
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .and_then(|body| {
                super::request_context::ContextUsage::with_native_window(
                    api,
                    &body,
                    None,
                    0,
                    self.native_window.as_deref(),
                )
                .estimated_input_tokens
            });
        *self.estimate.lock().unwrap_or_else(|e| e.into_inner()) = estimate;
    }

    pub(crate) fn input(
        &self,
        measured: Option<u64>,
    ) -> crate::services::compaction::CompactionInput {
        crate::services::compaction::CompactionInput {
            measured,
            estimated: *self.estimate.lock().unwrap_or_else(|e| e.into_inner()),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RequestOptions {
    pub(super) codex_pool: std::sync::Arc<super::codex_websocket::Pool>,
    pub(super) settings_root: Option<std::path::PathBuf>,
    pub(crate) compaction_wire: Option<CompactionWire>,
    pub(crate) side_metrics: Option<super::side_metrics::MetricsStore>,
    pub(crate) handoff: Option<Arc<Handoff>>,
    /// Space the receiving model can spare for the portable summary.
    pub(crate) handoff_output_limit: Option<u32>,
    pub(crate) suggestion_guard: Option<(
        std::sync::Arc<crate::session_files::suggestion::SuggestionGuard>,
        std::time::Instant,
    )>,
    pub session_id: Option<String>,
    pub compact: bool,
    pub recording: Option<super::request_recording::RecordingContext>,
    pub purpose: String,
    pub compaction_stage: Option<String>,
    pub compaction_label: Option<String>,
    pub model_request_id: Option<String>,
    pub(crate) compaction_record: Option<(
        std::path::PathBuf,
        super::request_recording::SharedProgress,
    )>,
}

impl RequestOptions {
    pub fn for_session(session_id: Option<&str>) -> Self {
        Self {
            session_id: session_id.map(str::to_owned),
            purpose: "main".into(),
            ..Default::default()
        }
    }

    pub fn from_root(root: &std::path::Path, session: Option<&str>, purpose: &str) -> Self {
        let mut options = Self::for_session(session).with_purpose(purpose);
        options.settings_root = Some(root.into());
        if session.is_some() && super::request_recording::Policy::default().enabled_at(root) {
            options.recording = Some(super::request_recording::RecordingContext {
                root: root.into(),
                parent_session_id: None,
            });
        }
        options
    }

    pub fn from_db(db: &(impl crate::db::session_store::RecordingPolicies + ?Sized), session: Option<&str>, purpose: &str) -> Self {
        Self::with_recording_parent(db, session, purpose).0
    }

    pub(super) fn with_recording_parent(db: &(impl crate::db::session_store::RecordingPolicies + ?Sized), session: Option<&str>, purpose: &str) -> (Self, Option<String>) {
        let mut options = Self::for_session(session).with_purpose(purpose);
        let Some(session) = session else { return (options,None) };
        let (policy, parent) = db.recording_policy_and_parent(session);
        options.settings_root = Some(db.recording_root().into());
        if policy.unwrap_or_default().enabled_at(db.recording_root()) {
            if purpose=="main" && parent.is_some() {options.purpose="subagent".into();}
            options.recording = Some(super::request_recording::RecordingContext {
                root:db.recording_root().into(),
                parent_session_id:parent.clone(),
            });
        }
        (options,parent)
    }

    /// Count requests made with these options in the session's usage.
    pub(crate) fn with_metrics(
        mut self,
        session: Option<crate::db::session_store::SessionDb>,
    ) -> Self {
        self.side_metrics = session.map(super::side_metrics::MetricsStore);
        self
    }

    pub fn with_purpose(mut self, purpose: &str) -> Self {
        self.purpose = purpose.into();
        self
    }

    pub(crate) fn set_handoff(
        &mut self,
        source_provider: &str,
        source_model: &str,
        target: &ResolvedProvider,
        fallback: Option<HandoffFallback>,
    ) {
        let handoff = Arc::new(Handoff {
            source_provider: source_provider.into(),
            source_model: source_model.into(),
            target_provider: target.provider.id.clone(),
            target_model: target.model.id.clone(),
            fallback,
            usage: Mutex::default(),
        });
        if let Some((_, progress)) = &self.compaction_record {
            progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .handoff_routes
                .push(handoff.clone());
        }
        self.handoff = Some(handoff);
    }

    pub(crate) fn is_source_handoff(&self) -> bool {
        self.handoff.as_ref().is_some_and(|h| h.fallback.is_none())
    }

    pub(crate) fn handoff_progress(&self, stage: &str) -> Option<String> {
        let h = self.handoff.as_deref()?;
        let from = &h.source_model;
        let to = &h.target_model;
        let route = match h.fallback {
            Some(reason) => format!("{} · Fallback: {to}", reason.as_str()),
            None => format!("Generating summary with {from}"),
        };
        let mut label = format!("Preparing model handoff: {from} → {to} · {route}");
        if !matches!(stage, "" | "final summary") {
            label.push_str(" · ");
            label.push_str(stage);
        }
        Some(label)
    }

    pub(crate) fn handoff_tokens(&self) -> (Option<u64>, Option<u64>) {
        let Some(h) = &self.handoff else {
            return (None, None);
        };
        let tokens = h.usage.lock().unwrap_or_else(|e| e.into_inner()).tokens();
        (tokens.input_including_cache(), tokens.output)
    }

    pub(crate) fn handoff_failed(&self) {
        if let Some((_, progress)) = &self.compaction_record {
            progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .handoff_failed = true;
        }
    }

    pub fn compaction(mut self, stage: &str) -> Self {
        self.compact = true;
        self.purpose = "compaction".into();
        self.compaction_label = Some(if self.handoff.is_some() {
            format!("handoff: {stage}")
        } else {
            stage.into()
        });
        self.compaction_stage = Some(
            if stage.contains("split")
                || stage.contains("retrying")
                || stage.contains("raised")
                || stage.contains(" merge")
            {
                "recovery"
            } else if stage.starts_with("fragment") {
                "segment"
            } else if stage.starts_with("merge") {
                "merge"
            } else if stage.starts_with("final") {
                "final"
            } else {
                stage
            }
            .into(),
        );
        self
    }

    pub(crate) fn observed(
        mut self,
        capture: Option<&super::request_context::ContextCapture>,
    ) -> Self {
        if let Some(id) = capture
            .and_then(|c| c.event.as_ref())
            .and_then(|(_, snapshot)| snapshot["id"].as_str())
        {
            self.model_request_id = Some(id.to_owned());
        }
        self
    }

    pub(crate) fn headers(&self, provider: &ResolvedProvider) -> anyhow::Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        if self.purpose == "suggestion" {
            headers.insert("x-dcl-request-kind", HeaderValue::from_static("suggestion"));
        }
        if is_deepseek(provider) {
            if let Some(session) = &self.session_id {
                // Never normalize or silently replace an external session ID.
                headers.insert(
                    "x-deepseek-harness-session-id",
                    HeaderValue::from_str(session)?,
                );
            }
            if self.compact {
                headers.insert("x-deepseek-harness-compact", HeaderValue::from_static("1"));
            }
        }
        Ok(headers)
    }
}

/// Provider identity or an exact DNS suffix, never a model-name substring.
pub fn is_deepseek(provider: &ResolvedProvider) -> bool {
    provider.provider.builtin_id.as_deref() == Some("deepseek")
        || reqwest::Url::parse(provider.provider.base_url.trim())
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
            .is_some_and(|host| host == "deepseek.com" || host.ends_with(".deepseek.com"))
}

/// Providers commonly keep an unused prefix for five minutes, the lifetime of
/// the ephemeral markers sent to Anthropic.
pub const PROMPT_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// How long an unused prompt prefix can be expected to stay cached. DeepSeek
/// keeps its disk cache for hours; one hour is a safe lower bound.
pub fn prompt_cache_lifetime(provider: &ResolvedProvider) -> std::time::Duration {
    if is_deepseek(provider) {
        std::time::Duration::from_secs(3600)
    } else {
        PROMPT_CACHE_TTL
    }
}

#[cfg(test)]
#[path = "tests/request_options_tests.rs"]
mod tests;
