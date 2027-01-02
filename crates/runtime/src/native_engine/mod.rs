pub mod auto_permissions;
pub mod provider_runtime;
pub mod anthropic_client;
pub mod openai_client;
pub mod engine_core;
pub mod effort;
pub mod handoff_approval;
pub mod provider_manager;
pub mod session_binding;
pub mod session_manager;
pub mod tool_loop;
// The durable owner path depends on the embedded QuickJS bridge.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod toolscript_job;
/// Script jobs run on computers only, so a phone never has one.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub mod toolscript_job {
    use std::path::{Path, PathBuf};

    pub(crate) fn in_background(_root: &Path, _id: &str) -> bool {
        false
    }
    pub(crate) fn notice(_root: &Path, _id: &str) -> Option<(String, PathBuf)> {
        None
    }
}
pub mod mcp_host;
pub mod request_trace;
pub(crate) mod request_identity;
pub(crate) mod reasoning;
pub mod request_options;
pub mod token_counter;
pub mod opencode_catalog;
pub mod models_dev;
pub mod task_context;
pub mod context_compressor;
pub mod workspace;
pub mod generation;
pub mod model_listing;
mod tool_call_ids;
mod tool_json;
mod file_state;
mod utf8_stream;
mod stream_retry;
mod model_http;
mod codex_websocket;

pub use engine_core::{ExecutorWait, NativeEngine};

pub mod request_context;
pub(crate) mod image_context;

pub mod permission_response;

pub mod runtime_agents;
pub mod child_session;
pub(crate) mod mcp_output;

pub mod request_recording;

pub mod suggestion;

pub(crate) mod side_metrics;
mod followup;
