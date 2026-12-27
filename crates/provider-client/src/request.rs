//! Native HTTP request construction. Account lookups are supplied by the caller.
use super::{codex_account, codex_url, endpoint, messages_url};
use anyhow::{bail, Context, Result};
use reqwest::header::HeaderMap;
use serde_json::Value;

mod cloud_auth;
pub use cloud_auth::google_token;

/// Whether the URL is the OpenAI-compatible endpoint of DeepSeek's own platform.
pub fn deepseek_platform(base_url: &str) -> bool {
    reqwest::Url::parse(base_url.trim()).is_ok_and(|url| {
        url.host_str() == Some("api.deepseek.com") && !url.path().starts_with("/anthropic")
    })
}

/// A provider without its own base URL uses the model's catalog URL, so one
/// built-in entry can serve several protocol endpoints (OpenCode Go).
pub fn resolved_base<'a>(configured: &'a str, entry: &'a Value, model: &'a Value) -> &'a str {
    let base = if configured.is_empty()
        || Some(configured) == entry["baseUrl"].as_str().map(|s| s.trim_end_matches('/'))
    {
        model["baseUrl"]
            .as_str()
            .or_else(|| entry["baseUrl"].as_str())
            .unwrap_or(configured)
    } else {
        configured
    };
    base.trim_end_matches('/')
}

pub fn transport(protocol: &str) -> Result<(&'static str, &'static str)> {
    match protocol {
        "mistral-conversations" => Ok(("mistral-conversations", "openai-completions")),
        "azure-openai-responses" => Ok(("azure-openai-responses", "openai-responses")),
        "openai-codex-responses" => Ok(("openai-codex-responses", "openai-responses")),
        "google-vertex" => Ok(("google-vertex", "google-generative-ai")),
        "bedrock-converse-stream" => Ok(("bedrock-converse-stream", "bedrock-converse-stream")),
        "openai-completions" => Ok(("openai-completions", "openai-completions")),
        "anthropic-messages" => Ok(("anthropic-messages", "anthropic-messages")),
        "openai-responses" => Ok(("openai-responses", "openai-responses")),
        "google-generative-ai" => Ok(("google-generative-ai", "google-generative-ai")),
        _ => bail!("Built-in protocol '{protocol}' is not implemented by the native Rust transport; no fallback protocol or Node process was used"),
    }
}

pub struct Endpoint<'a> {
    pub entry: &'a Value,
    pub model: &'a Value,
    pub model_id: &'a str,
    pub configured: &'a str,
}

impl Endpoint<'_> {
    pub fn resolve(
        &self,
        protocol: &str,
        api: &str,
        key: &str,
        env: impl Fn(&str) -> Result<String>,
    ) -> Result<(String, String)> {
        let Self {
            entry,
            model,
            model_id,
            configured,
        } = *self;
        let configured = configured.trim_end_matches('/');
        let region = if protocol == "bedrock-converse-stream" {
            model_id
                .strip_prefix("arn:aws:bedrock:")
                .and_then(|s| s.split(':').next())
                .map(str::to_string)
                .or_else(|| env("AWS_REGION").ok())
                .or_else(|| env("AWS_DEFAULT_REGION").ok())
                .or_else(|| {
                    reqwest::Url::parse(if configured.is_empty() {
                        model["baseUrl"].as_str().unwrap_or_default()
                    } else {
                        configured
                    })
                    .ok()
                    .and_then(|u| {
                        u.host_str()
                            .and_then(|h| h.strip_prefix("bedrock-runtime."))
                            .and_then(|h| h.split('.').next())
                            .map(str::to_string)
                    })
                })
                .unwrap_or_else(|| "us-east-1".into())
        } else {
            String::new()
        };
        let base = resolved_base(configured, entry, model);
        let base = if protocol == "bedrock-converse-stream"
            && (configured.is_empty() || configured.contains(".amazonaws.com"))
        {
            format!(
                "https://bedrock-runtime.{region}.amazonaws.com{}",
                if region.starts_with("cn-") { ".cn" } else { "" }
            )
        } else if protocol == "google-vertex" && (base.is_empty() || base.contains("{location}")) {
            if !key.is_empty() && key != "gcp-vertex-credentials" {
                "https://aiplatform.googleapis.com/v1/publishers/google".to_string()
            } else {
                let project = env("GOOGLE_CLOUD_PROJECT")
                    .or_else(|_| env("GCLOUD_PROJECT"))
                    .context("Vertex ADC requires GOOGLE_CLOUD_PROJECT")?;
                let location = env("GOOGLE_CLOUD_LOCATION")
                    .context("Vertex ADC requires GOOGLE_CLOUD_LOCATION")?;
                let host = if location == "global" {
                    "aiplatform.googleapis.com".to_string()
                } else {
                    format!("{location}-aiplatform.googleapis.com")
                };
                format!(
                    "https://{host}/v1/projects/{}/locations/{}/publishers/google",
                    urlencoding::encode(&project),
                    urlencoding::encode(&location)
                )
            }
        } else if protocol == "azure-openai-responses" && base.is_empty() {
            env("AZURE_OPENAI_BASE_URL")
                .or_else(|_| {
                    env("AZURE_OPENAI_RESOURCE_NAME")
                        .map(|r| format!("https://{r}.openai.azure.com/openai/v1"))
                })
                .unwrap_or_default()
        } else {
            base.to_string()
        };
        if base.is_empty() {
            bail!("Provider {} requires an explicit base URL", entry["id"]);
        }
        let mut base = base;
        for name in ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_GATEWAY_ID"] {
            let placeholder = format!("{{{name}}}");
            if base.contains(&placeholder) {
                base = base.replace(
                    &placeholder,
                    &urlencoding::encode(
                        &env(name).with_context(|| format!("Provider endpoint requires {name}"))?,
                    ),
                );
            }
        }
        let base = base.trim_end_matches('/');
        let url = match api {
            "openai-completions" => {
                if protocol == "mistral-conversations" && !base.ends_with("/v1") {
                    endpoint(base, "/v1/chat/completions")
                } else {
                    endpoint(base, "/chat/completions")
                }
            }
            // DeepSeek serves this API under its own path, also to one model of a provider.
            "anthropic-messages" if deepseek_platform(base) => {
                messages_url(&format!("{}/anthropic", base.trim_end_matches("/v1")))
            }
            "anthropic-messages" => messages_url(base),
            "openai-responses" if protocol == "openai-codex-responses" => {
                codex_url(base, entry["id"] == "openai-codex")
            }
            "openai-responses" if protocol == "azure-openai-responses" => {
                let parsed = reqwest::Url::parse(base).context("Invalid Azure base URL")?;
                let base = if parsed.path().trim_matches('/').is_empty() {
                    format!("{base}/openai/v1")
                } else if parsed.path() == "/openai" {
                    format!("{base}/v1")
                } else {
                    base.to_string()
                };
                format!(
                    "{}?api-version={}",
                    endpoint(&base, "/responses"),
                    urlencoding::encode(
                        &env("AZURE_OPENAI_API_VERSION").unwrap_or_else(|_| "v1".into())
                    )
                )
            }
            "openai-responses" => endpoint(base, "/responses"),
            "bedrock-converse-stream" => format!(
                "{base}/model/{}/converse-stream",
                urlencoding::encode(model_id)
            ),
            _ => {
                let parsed = reqwest::Url::parse(base).context("Invalid Gemini base URL")?;
                let base = if protocol == "google-generative-ai"
                    && parsed.path().trim_matches('/').is_empty()
                {
                    format!("{base}/v1beta")
                } else {
                    base.to_string()
                };
                format!(
                    "{base}/models/{}:streamGenerateContent?alt=sse",
                    urlencoding::encode(model_id)
                )
            }
        };
        Ok((url, region))
    }
}

pub fn catalog_headers(
    entry: &Value,
    protocol: &str,
    api: &str,
    key: &str,
    initiator: &str,
    vision: bool,
) -> Result<reqwest::header::HeaderMap> {
    use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
    let sensitive = |value: &str| -> Result<HeaderValue> {
        let mut header = HeaderValue::from_str(value)?;
        header.set_sensitive(true);
        Ok(header)
    };
    let mut headers = HeaderMap::new();
    if entry["id"] == "github-copilot" {
        headers.insert("x-initiator", HeaderValue::from_str(initiator)?);
        headers.insert(
            "openai-intent",
            HeaderValue::from_static("conversation-edits"),
        );
        if vision {
            headers.insert("copilot-vision-request", HeaderValue::from_static("true"));
        }
    }
    if protocol == "openai-codex-responses" {
        if entry["id"] == "openai-codex" {
            headers.insert(
                "chatgpt-account-id",
                HeaderValue::from_str(&codex_account(key)?)?,
            );
        } else if let Ok(account) = codex_account(key) {
            headers.insert("chatgpt-account-id", HeaderValue::from_str(&account)?);
        }
        headers.insert(
            "openai-beta",
            HeaderValue::from_static("responses=experimental"),
        );
    }
    if entry["id"] == "cloudflare-ai-gateway" {
        headers.insert("cf-aig-authorization", sensitive(&format!("Bearer {key}"))?);
    } else if protocol == "azure-openai-responses" {
        headers.insert("api-key", sensitive(key)?);
    } else if !key.is_empty() && matches!(api, "openai-completions" | "openai-responses") {
        headers.insert(AUTHORIZATION, sensitive(&format!("Bearer {key}"))?);
    }
    Ok(headers)
}

pub fn compact_url(url: &str, protocol: &str) -> Result<reqwest::Url> {
    let mut url = reqwest::Url::parse(url).context("Native compaction requires a gateway URL")?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && (url.query().is_none() || protocol == "azure-openai-responses"),
        "Invalid native compaction gateway URL"
    );
    url.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("Invalid native compaction path"))?
        .push("compact");
    Ok(url)
}

/// Build a fresh POST on every attempt, including a new Bedrock signature.
pub struct StreamRequest<'a> {
    pub api: &'a str,
    pub entry: &'a Value,
    pub url: &'a str,
    pub region: &'a str,
    pub key: &'a str,
    pub google_token: Option<&'a str>,
    pub encoded_body: String,
    pub transport_headers: HeaderMap,
}

impl StreamRequest<'_> {
    pub fn build(
        self,
        client: &reqwest::Client,
        identity_headers: HeaderMap,
        harness_headers: HeaderMap,
        external_anthropic_auth: bool,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<reqwest::RequestBuilder> {
        let Self {
            api,
            entry,
            url,
            region,
            key,
            google_token,
            encoded_body,
            transport_headers,
        } = self;
        let mut request = client
            .post(url)
            .headers(transport_headers)
            .headers(identity_headers)
            .headers(harness_headers)
            .header("content-type", "application/json");
        match api {
            "anthropic-messages" => {
                request = request.header("anthropic-version", "2023-06-01");
                if !external_anthropic_auth {
                    if entry["id"] == "github-copilot" || key.starts_with("sk-ant-oat") {
                        request = request.bearer_auth(key);
                    } else if entry["id"] != "cloudflare-ai-gateway" {
                        request = request.header("x-api-key", key);
                    }
                }
            }
            "google-generative-ai" => {
                if let Some(token) = google_token {
                    request = request.bearer_auth(token);
                } else {
                    request = request.header("x-goog-api-key", key);
                }
            }
            "bedrock-converse-stream" => {
                if key.is_empty() {
                    request =
                        request.headers(cloud_auth::aws_headers(url, region, &encoded_body, env)?);
                } else {
                    request = request.bearer_auth(key);
                }
            }
            _ => {}
        }
        Ok(request.body(encoded_body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn azure_compact_preserves_version_and_rejects_unsafe_urls() -> Result<()> {
        let (protocol, api) = transport("azure-openai-responses")?;
        let (url, _) = Endpoint {
            entry: &Value::Null,
            model: &Value::Null,
            model_id: "test",
            configured: "",
        }
        .resolve(protocol, api, "key", |name| match name {
            "AZURE_OPENAI_RESOURCE_NAME" => Ok("example".into()),
            "AZURE_OPENAI_API_VERSION" => Ok("test/1".into()),
            _ => bail!("not configured"),
        })?;
        assert_eq!(
            compact_url(&url, protocol)?.as_str(),
            "https://example.openai.azure.com/openai/v1/responses/compact?api-version=test%2F1"
        );
        assert!(compact_url(&url, api).is_err());
        assert!(compact_url("https://user@example.org/responses", protocol).is_err());
        assert!(compact_url("https://example.org/responses#fragment", protocol).is_err());
        Ok(())
    }

    #[test]
    fn cloudflare_anthropic_only_sends_gateway_credentials() -> Result<()> {
        let entry = json!({"id":"cloudflare-ai-gateway"});
        let api = "anthropic-messages";
        let request = StreamRequest {
            api,
            entry: &entry,
            url: "https://example.org/v1/messages",
            region: "",
            key: "key",
            google_token: None,
            encoded_body: "{}".into(),
            transport_headers: catalog_headers(&entry, api, api, "key", "user", false)?,
        }
        .build(
            &reqwest::Client::new(),
            HeaderMap::new(),
            HeaderMap::new(),
            false,
            |_| panic!("unexpected credential lookup"),
        )?
        .build()?;
        let headers = request.headers();
        assert!(headers["cf-aig-authorization"].is_sensitive());
        assert_eq!(headers["anthropic-version"], "2023-06-01");
        assert!(!headers.contains_key("authorization"));
        assert!(!headers.contains_key("x-api-key"));
        Ok(())
    }
}
