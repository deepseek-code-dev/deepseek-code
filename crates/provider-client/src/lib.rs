//! Protocol details shared by the native engine and the small HTTP client.
use anyhow::{Context, Result};
use base64::Engine;
use serde_json::Value;

#[cfg(feature = "curl")]
mod http;
#[cfg(feature = "curl")]
mod wire;
#[cfg(feature = "curl")]
pub use http::Client;

#[cfg(feature = "native")]
pub mod bedrock;
#[cfg(feature = "native")]
pub mod events;
#[cfg(feature = "discovery")]
pub mod model_listing;
#[cfg(feature = "native")]
pub mod request;

/// Strip API suffixes before appending an OpenAI-compatible `/v1` path.
pub fn normalize_base_url(url: &str) -> String {
    let clean = url.trim_end_matches('/');
    let clean = clean
        .strip_suffix("/chat/completions")
        .or_else(|| clean.strip_suffix("/messages"))
        .or_else(|| clean.strip_suffix("/anthropic"))
        .or_else(|| clean.strip_suffix("/v1"))
        .unwrap_or(clean)
        .trim_end_matches('/');
    clean.strip_suffix("/v1").unwrap_or(clean).to_owned()
}

pub fn endpoint(base: &str, suffix: &str) -> String {
    if base.ends_with(suffix) {
        base.to_owned()
    } else {
        format!("{base}{suffix}")
    }
}

pub fn messages_url(base: &str) -> String {
    if base.ends_with("/messages") || base.ends_with("/v1") {
        endpoint(base, "/messages")
    } else {
        endpoint(base, "/v1/messages")
    }
}

pub fn codex_url(base: &str, official: bool) -> String {
    if base.ends_with("/codex")
        || base.ends_with("/codex/responses")
        || (!official && (base.ends_with("/v1") || base.ends_with("/responses")))
    {
        endpoint(base, "/responses")
    } else {
        endpoint(base, "/codex/responses")
    }
}

pub fn codex_account(token: &str) -> Result<String> {
    let payload = token
        .split('.')
        .nth(1)
        .context("Codex requires an OAuth access token with an account claim")?;
    let data = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .context("Invalid Codex token encoding")?;
    let payload: Value = serde_json::from_slice(&data).context("Invalid Codex token payload")?;
    payload["https://api.openai.com/auth"]["chatgpt_account_id"]
        .as_str()
        .map(str::to_string)
        .context("Codex token has no account claim")
}
