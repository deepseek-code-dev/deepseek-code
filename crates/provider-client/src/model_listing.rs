//! Discovery of the model IDs an endpoint advertises.
use anyhow::{bail, Context, Result};
use deepseek_code_provider_config::{ModelConfig, ThinkingLevelMap, EFFORT_LEVELS, INPUT_TYPES};
use reqwest::Client;
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

/// Backstop for a caller that passes no deadline of its own. Callers that apply
/// their own total timeout (20 seconds in the CLI) stay authoritative, so their
/// message is the one a stalled endpoint reports.
const LIST_TIMEOUT: Duration = Duration::from_secs(30);
/// A page cap keeps a misbehaving cursor from looping forever.
const MAX_PAGES: usize = 50;
const PAGE_SIZE: &str = "1000";

struct ListingClient {
    http: Client,
    before_send: fn() -> std::io::Result<()>,
}

#[derive(Clone, Copy)]
enum Auth {
    Bearer,
    Anthropic,
    Gemini,
}

/// The listing URL and auth style for each protocol. OpenAI-compatible servers
/// answer `/v1/models`; Anthropic keeps `/v1` in some proxy addresses; Gemini
/// uses `/v1beta/models`.
fn endpoint(protocol: &str, base_url: &str) -> (String, Auth) {
    let base = base_url.trim().trim_end_matches('/');
    match protocol.to_ascii_lowercase().as_str() {
        "anthropic" | "claude" | "anthropic-messages" => {
            let base = base.strip_suffix("/messages").unwrap_or(base);
            let url = if base.contains("/v1") {
                format!("{base}/models")
            } else {
                format!("{base}/v1/models")
            };
            (url, Auth::Anthropic)
        }
        "gemini" | "google-generative-ai" => {
            let url = if base.contains("/v1beta") {
                format!("{base}/models")
            } else {
                format!("{base}/v1beta/models")
            };
            (url, Auth::Gemini)
        }
        _ => {
            // normalize_base_url strips a trailing /v1 or /chat/completions.
            let base = crate::normalize_base_url(base.strip_suffix("/responses").unwrap_or(base));
            (format!("{base}/v1/models"), Auth::Bearer)
        }
    }
}

/// A readable excerpt for error messages; response bodies are untrusted data.
fn excerpt(body: &str) -> String {
    let body = body.trim();
    if body.is_empty() {
        return "empty response".into();
    }
    body.chars().take(200).collect()
}

fn starts_with_ignore_case(value: &str, prefix: &str) -> bool {
    value
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Web pages mean the address is not an API base; their HTML is not useful.
fn is_web_page(body: &str, content_type: Option<&str>) -> bool {
    let head = body.trim_start();
    starts_with_ignore_case(head, "<!doctype html")
        || starts_with_ignore_case(head, "<html")
        || content_type.is_some_and(|value| value.to_ascii_lowercase().contains("text/html"))
}

fn web_page_error(status: reqwest::StatusCode) -> anyhow::Error {
    anyhow::anyhow!(
        "The endpoint answered {status} with a web page, not an API response; check that the Base URL is the API base (it usually ends in /v1)."
    )
}

/// What one list entry's model ID means for the protocol that returned it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum IdField {
    /// OpenAI-compatible endpoints may return Codex catalogs with `slug` IDs.
    OpenAi,
    Anthropic,
    /// Gemini resource names carry a `models/` prefix that is not part of the ID.
    GeminiResource,
}

fn model_id(entry: &Value, field: IdField, index: usize) -> Result<String> {
    let raw = match field {
        IdField::GeminiResource => entry.get("name"),
        IdField::Anthropic => entry.get("id").or_else(|| entry.get("name")),
        IdField::OpenAi => entry
            .get("id")
            .or_else(|| entry.get("name"))
            .or_else(|| entry.get("slug")),
    };
    let raw = match raw {
        Some(Value::String(raw)) => raw.as_str(),
        Some(_) => bail!(
            "Model list entry {} has a model ID that is not a string; the model list is incomplete",
            index + 1
        ),
        None => bail!(
            "Model list entry {} has no model ID; the model list is incomplete",
            index + 1
        ),
    };
    let id = match field {
        IdField::GeminiResource => raw.strip_prefix("models/").unwrap_or(raw),
        IdField::OpenAi | IdField::Anthropic => raw,
    };
    // The CLI stores `provider::model`, so whitespace, control characters and
    // `::` cannot round-trip; rewriting or dropping an ID would delete models.
    if id.is_empty() || id.chars().any(|c| c.is_whitespace() || c.is_control()) || id.contains("::")
    {
        bail!(
            "Model list entry {} has an unusable model ID; the model list is incomplete",
            index + 1
        );
    }
    Ok(id.to_owned())
}

/// One model entry returned by an endpoint's model-listing API, including any
/// context/output limits or vision capabilities the endpoint declared.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListedModel {
    pub id: String,
    pub name: Option<String>,
    pub context_window: Option<u32>,
    pub max_tokens: Option<u32>,
    pub input: Option<Vec<String>>,
    pub reasoning: Option<bool>,
    pub thinking_level_map: Option<ThinkingLevelMap>,
    pub capabilities: Vec<String>,
}

impl ListedModel {
    pub fn merge_reasoning_into(&self, model: &mut ModelConfig) {
        model.merge_reasoning(self.reasoning, self.thinking_level_map.as_ref());
    }
}

/// Some gateways report limits as decimal strings with K or M suffixes.
fn discovery_token(value: &Value) -> Option<u32> {
    if let Some(n) = value.as_u64() {
        return u32::try_from(n).ok().filter(|n| *n > 0);
    }
    let text = value.as_str()?.trim().to_ascii_lowercase();
    let (number, multiplier) = if let Some(n) = text.strip_suffix('k') {
        (n, 1000.0)
    } else if let Some(n) = text.strip_suffix('m') {
        (n, 1000000.0)
    } else {
        (text.as_str(), 1.0)
    };
    let n = number.trim().parse::<f64>().ok()? * multiplier;
    (n.is_finite() && n >= 1.0 && n <= u32::MAX as f64 && n.fract() == 0.0).then_some(n as u32)
}

pub fn parse_input(entry: &Value) -> Option<Vec<String>> {
    for path in [
        entry.get("modalities").and_then(|m| m.get("input")),
        entry.get("input"),
        entry.get("input_modalities"),
        entry.get("supportedInputModalities"),
        entry.pointer("/capabilities/input_modalities"),
        entry.get("inputTypes"),
        entry.get("input_types"),
        entry
            .get("architecture")
            .and_then(|a| a.get("input_modalities")),
    ] {
        if let Some(items) = path.and_then(Value::as_array) {
            let mut types = Vec::new();
            for item in items.iter().filter_map(Value::as_str) {
                let lower = item.trim().to_ascii_lowercase();
                let kind = match lower.as_str() {
                    "application/pdf" | "document" => "pdf",
                    other => other.split('/').next().unwrap_or_default(),
                };
                if INPUT_TYPES.contains(&kind) && !types.iter().any(|v| v == kind) {
                    types.push(kind.to_owned());
                }
            }
            if !types.is_empty() {
                return Some(types);
            }
        }
    }
    if let Some(vision) = parse_vision_hint(entry) {
        return Some(if vision {
            vec!["text".into(), "image".into()]
        } else {
            vec!["text".into()]
        });
    }
    if let Some(modality) = entry
        .pointer("/architecture/modality")
        .and_then(Value::as_str)
    {
        let input: Vec<_> = modality
            .split("->")
            .next()
            .unwrap_or_default()
            .split('+')
            .filter(|s| INPUT_TYPES.contains(s))
            .map(str::to_owned)
            .collect();
        if !input.is_empty() {
            return Some(input);
        }
    }
    let vision = entry.get("vision")?.as_bool()?;
    let text = ["/supports_text", "/supportsText", "/capabilities/text"]
        .iter()
        .find_map(|path| entry.pointer(path).and_then(Value::as_bool))
        .unwrap_or(true);
    match (text, vision) {
        (true, true) => Some(vec!["text".into(), "image".into()]),
        (true, false) => Some(vec!["text".into()]),
        (false, true) => Some(vec!["image".into()]),
        (false, false) => None,
    }
}

fn parse_vision_hint(entry: &Value) -> Option<bool> {
    if let Some(value) = entry
        .get("supports_vision")
        .or_else(|| entry.get("supportsVision"))
        .and_then(Value::as_bool)
    {
        return Some(value);
    }
    if let Some(caps) = entry.get("capabilities").and_then(Value::as_object) {
        if let Some(vision) = caps.get("vision").and_then(Value::as_bool) {
            return Some(vision);
        }
        if let Some(image) = caps.get("image_input").and_then(|v| {
            v.as_bool()
                .or_else(|| v.get("supported").and_then(Value::as_bool))
        }) {
            return Some(image);
        }
    }
    None
}

/// Preserve wire spellings (including `none` for logical `off`).
fn effort_map<'a>(efforts: impl Iterator<Item = &'a str>) -> Option<ThinkingLevelMap> {
    let mut levels = ThinkingLevelMap::new();
    for wire in efforts {
        let wire = wire.trim();
        let logical = wire.to_ascii_lowercase();
        let level = if logical == "none" { "off" } else { &logical };
        if EFFORT_LEVELS.contains(&level) {
            levels.insert(level.to_owned(), Some(wire.to_owned()));
        }
    }
    (!levels.is_empty()).then_some(levels)
}

/// A missing or empty list is not evidence that reasoning is unsupported.
pub fn parse_reasoning(entry: &Value) -> (Option<bool>, Option<ThinkingLevelMap>) {
    let reasoning = [
        "/reasoning",
        "/supports_reasoning",
        "/supportsReasoning",
        "/capabilities/reasoning",
    ]
    .iter()
    .filter_map(|path| entry.pointer(path))
    .find_map(|value| value.as_bool().or_else(|| value["supported"].as_bool()));
    let levels = [
        "/thinkingLevelMap",
        "/thinking_level_map",
        "/capabilities/reasoning/thinkingLevelMap",
        "/capabilities/reasoning/effort",
        "/supported_reasoning_efforts",
        "/supportedReasoningEfforts",
        "/reasoning/effort",
    ]
    .iter()
    .filter_map(|path| entry.pointer(path))
    .find_map(|value| {
        if value.is_object() {
            return serde_json::from_value::<ThinkingLevelMap>(value.clone()).ok();
        }
        effort_map(value.as_array()?.iter().filter_map(Value::as_str))
    });
    if levels.is_some() {
        return (reasoning, levels);
    }

    // Codex catalogs advertise effort/description pairs, often without a flag.
    let levels = entry["supported_reasoning_levels"]
        .as_array()
        .and_then(|items| {
            effort_map(
                items
                    .iter()
                    .filter_map(|item| item.as_str().or_else(|| item["effort"].as_str())),
            )
        });
    let reasoning = reasoning.or_else(|| {
        levels
            .as_ref()?
            .keys()
            .any(|level| level != "off")
            .then_some(true)
    });
    (reasoning, levels)
}

fn parse_capabilities(entry: &Value, reasoning: Option<bool>) -> Vec<String> {
    let mut caps = Vec::new();
    if reasoning == Some(true) {
        caps.push("reasoning".into());
    }
    let Some(obj) = entry.get("capabilities").and_then(Value::as_object) else {
        return caps;
    };
    let flag = |key: &str| {
        obj.get(key).is_some_and(|value| {
            value.as_bool() == Some(true)
                || value.get("supported").and_then(Value::as_bool) == Some(true)
        })
    };
    if flag("tool_use") || flag("tools") || flag("tool_call") || flag("function_calling") {
        caps.push("tools".into());
    }
    if flag("structured_output") || flag("structured_outputs") {
        caps.push("structured output".into());
    }
    caps
}

fn listed_model(entry: &Value, field: IdField, index: usize) -> Result<ListedModel> {
    let id = model_id(entry, field, index)?;
    let name = entry
        .get("display_name")
        .or_else(|| entry.get("displayName"))
        .or_else(|| {
            if field == IdField::GeminiResource {
                None
            } else {
                entry.get("name")
            }
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != id)
        .map(str::to_owned);
    let limit = |paths: &[&str]| {
        paths
            .iter()
            .find_map(|path| entry.pointer(path).and_then(discovery_token))
    };
    let context_window = limit(&[
        "/limit/context",
        "/context_window",
        "/contextWindow",
        "/context_length",
        "/max_input_tokens",
        "/inputTokenLimit",
        "/max_context_window",
        "/max_context_length",
        "/input_token_limit",
        "/limits/context",
        "/limits/context_length",
        "/top_provider/context_length",
    ]);
    let max_tokens = limit(&[
        "/limit/output",
        "/max_output_tokens",
        "/maxOutputTokens",
        "/max_tokens",
        "/maxTokens",
        "/outputTokenLimit",
        "/output_token_limit",
        "/limits/output",
        "/top_provider/max_completion_tokens",
    ]);
    let input = parse_input(entry);
    let (reasoning, thinking_level_map) = parse_reasoning(entry);
    let capabilities = parse_capabilities(entry, reasoning);
    Ok(ListedModel {
        id,
        name,
        context_window,
        max_tokens,
        input,
        reasoning,
        thinking_level_map,
        capabilities,
    })
}

fn listed_models(entries: &[Value], field: IdField) -> Result<Vec<ListedModel>> {
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| listed_model(entry, field, index))
        .collect()
}

fn authenticated(
    request: reqwest::RequestBuilder,
    auth: Auth,
    api_key: &str,
) -> reqwest::RequestBuilder {
    if api_key.is_empty() {
        return request;
    }
    match auth {
        Auth::Bearer => request.bearer_auth(api_key),
        Auth::Anthropic => request
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01"),
        Auth::Gemini => request.header("x-goog-api-key", api_key),
    }
}

/// Percent-encodings of a key, allowing each character either literal or
/// escaped, because a path segment and a query value escape different sets.
/// Returns nothing when the combinations would grow too large.
fn percent_variants(key: &str) -> Vec<String> {
    const MAX_VARIANTS: usize = 512;
    let mut variants = vec![String::new()];
    for byte in key.bytes() {
        let mut choices = Vec::new();
        if byte.is_ascii_alphanumeric() {
            choices.push((byte as char).to_string());
        } else {
            choices.push(format!("%{byte:02X}"));
            choices.push(format!("%{byte:02x}"));
            let legal_in_a_path = byte.is_ascii_graphic()
                && !matches!(
                    byte,
                    b'%' | b'&' | b'=' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>' | b'`' | b' '
                );
            if legal_in_a_path {
                choices.push((byte as char).to_string());
            }
        }
        if variants.len().saturating_mul(choices.len()) > MAX_VARIANTS {
            return Vec::new();
        }
        let mut next = Vec::with_capacity(variants.len() * choices.len());
        for prefix in &variants {
            for choice in &choices {
                next.push(format!("{prefix}{choice}"));
            }
        }
        variants = next;
    }
    variants
}

/// Every textual form a credential can take in a response body or a URL.
/// Endpoints quote keys after encoding them (a query string, a resource path,
/// a JSON blob), so redacting only the literal key is not enough.
fn secret_forms(key: &str) -> Vec<String> {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    use base64::Engine as _;

    let mut forms = vec![key.to_owned()];
    forms.extend(percent_variants(key));
    let unreserved =
        |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
    // The two uniform conventions, in case the combinations were too many.
    for (encode_reserved_only, upper) in
        [(false, true), (false, false), (true, true), (true, false)]
    {
        let mut encoded = String::with_capacity(key.len());
        for byte in key.bytes() {
            let literal = if encode_reserved_only {
                unreserved(byte)
            } else {
                byte.is_ascii_alphanumeric()
            };
            if literal {
                encoded.push(byte as char);
            } else if upper {
                encoded.push_str(&format!("%{byte:02X}"));
            } else {
                encoded.push_str(&format!("%{byte:02x}"));
            }
        }
        forms.push(encoded);
    }
    for engine in [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD] {
        forms.push(engine.encode(key));
    }
    forms.sort_by_key(|form| std::cmp::Reverse(form.len()));
    forms.dedup();
    forms
}

/// Removes every encoding of a credential from text shown to the user.
pub fn redact_secrets(text: &str, api_key: &str) -> String {
    let key = api_key.trim();
    if key.is_empty() {
        return text.to_owned();
    }
    let mut redacted = text.to_owned();
    for form in secret_forms(key) {
        if !form.is_empty() {
            redacted = redacted.replace(&form, "[redacted]");
        }
    }
    redacted
}

/// The endpoint address without credentials or query values, for messages.
/// A cursor in the query is not a credential, but it is a token from the
/// endpoint and is not repeated either. Credentials embedded in the path are
/// replaced in every encoding.
pub fn display_url(raw: &str, api_key: &str) -> String {
    let shown = if let Ok(url) = reqwest::Url::parse(raw) {
        match url.host_str() {
            Some(host) => {
                let port = url
                    .port()
                    .map(|port| format!(":{port}"))
                    .unwrap_or_default();
                format!("{}://{host}{port}{}", url.scheme(), url.path())
            }
            None => url.path().to_owned(),
        }
    } else {
        // Not a URL: drop anything that could be user information or a query.
        let rest = raw.rsplit('@').next().unwrap_or(raw);
        rest.split(['?', '#']).next().unwrap_or(rest).to_owned()
    };
    redact_secrets(&shown, api_key)
}

fn page_url(url: &str, pairs: &[(&str, &str)], api_key: &str) -> Result<reqwest::Url> {
    let mut url = reqwest::Url::parse(url)
        .with_context(|| format!("Could not parse {}", display_url(url, api_key)))?;
    if !pairs.is_empty() {
        let mut query = url.query_pairs_mut();
        for (name, value) in pairs {
            query.append_pair(name, value);
        }
    }
    Ok(url)
}

fn is_opencode_host(url: &reqwest::Url) -> bool {
    url.host_str()
        .map(str::to_ascii_lowercase)
        .is_some_and(|host| host == "opencode.ai" || host.ends_with(".opencode.ai"))
}

/// A listing failure that shows the connection itself is wrong: the address
/// could not be reached, or the endpoint refused the credential. Other
/// failures, such as an endpoint without a model list, leave the connection
/// usable with a model entered by hand.
#[derive(Debug)]
pub enum ConnectionRejected {
    Unreachable(String),
    Credential(String),
}

impl std::fmt::Display for ConnectionRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(message) | Self::Credential(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ConnectionRejected {}

/// The rejection behind a listing error, if the connection itself failed.
pub fn connection_rejected(error: &anyhow::Error) -> Option<&ConnectionRejected> {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ConnectionRejected>())
}

async fn get_page(
    client: &ListingClient,
    url: reqwest::Url,
    auth: Auth,
    api_key: &str,
) -> Result<Value> {
    let mut request = authenticated(client.http.get(url.clone()), auth, api_key);
    if is_opencode_host(&url) {
        request = request.header(
            "x-opencode-session",
            format!("dcl-list-{}", uuid::Uuid::new_v4()),
        );
    }
    (client.before_send)()?;
    let response = match request.send().await {
        Ok(response) => response,
        // The transport error repeats the full URL, including a cursor in the
        // query, so only a classified reason is kept.
        Err(error) => {
            let reason = if error.is_timeout() {
                "the request timed out"
            } else if error.is_connect() {
                "the connection failed"
            } else {
                "the request failed"
            };
            return Err(ConnectionRejected::Unreachable(format!(
                "Could not reach {}: {reason}",
                display_url(url.as_str(), api_key)
            ))
            .into());
        }
    };
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = match response.text().await {
        Ok(body) => body,
        Err(_) => bail!(
            "Could not read the response from {}",
            display_url(url.as_str(), api_key)
        ),
    };
    // Gemini answers 400 for an invalid key; a gateway may refuse with a page.
    if matches!(status.as_u16(), 400 | 401 | 403) {
        let excerpt = if is_web_page(&body, content_type.as_deref()) {
            "a web page".to_owned()
        } else {
            redacted_excerpt(&body, api_key)
        };
        return Err(ConnectionRejected::Credential(format!(
            "The endpoint answered {status}: {excerpt}"
        ))
        .into());
    }
    if is_web_page(&body, content_type.as_deref()) {
        return Err(web_page_error(status));
    }
    if !status.is_success() {
        bail!(
            "The endpoint answered {status}: {}",
            redacted_excerpt(&body, api_key)
        );
    }
    serde_json::from_str(&body).with_context(|| {
        format!(
            "The response is not JSON: {}",
            redacted_excerpt(&body, api_key)
        )
    })
}

/// An excerpt that never repeats the credential, in any encoding, if the
/// endpoint echoes it. Only a bounded window is scanned so a large body does
/// not multiply by the number of encodings.
fn redacted_excerpt(body: &str, api_key: &str) -> String {
    let window: String = body.chars().take(4096).collect();
    excerpt(&redact_secrets(&window, api_key))
}

fn model_entries<'a>(value: &'a Value, fields: &[&str]) -> Result<&'a [Value]> {
    for field in fields {
        if let Some(entries) = value.get(*field) {
            // Never echo the body: a 200 response can repeat the credential.
            return match entries {
                Value::Array(entries) => Ok(entries.as_slice()),
                _ => bail!(
                    "The response field {field} is not a model list; the model list is incomplete"
                ),
            };
        }
    }
    match fields {
        [field] => bail!("The response has no {field} model list; the model list is incomplete"),
        _ => bail!(
            "The response has no model list in {}; the model list is incomplete",
            fields.join(" or ")
        ),
    }
}

fn finish(mut models: Vec<ListedModel>) -> Result<Vec<ListedModel>> {
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    if models.is_empty() {
        bail!("The endpoint returned no models");
    }
    Ok(models)
}

/// Anthropic pages with `after_id` and reports `has_more` plus `last_id`.
async fn list_anthropic(
    client: &ListingClient,
    url: &str,
    api_key: &str,
) -> Result<Vec<ListedModel>> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let page = match &cursor {
            Some(cursor) => page_url(url, &[("limit", PAGE_SIZE), ("after_id", cursor)], api_key)?,
            None => page_url(url, &[("limit", PAGE_SIZE)], api_key)?,
        };
        let value = get_page(client, page, Auth::Anthropic, api_key).await?;
        models.extend(listed_models(
            model_entries(&value, &["data"])?,
            IdField::Anthropic,
        )?);
        // `has_more` is the only completeness signal: a missing or non-boolean
        // value cannot be treated as the last page.
        match value.get("has_more") {
            Some(Value::Bool(false)) => return finish(models),
            Some(Value::Bool(true)) => {}
            Some(_) => bail!(
                "The endpoint returned a non-boolean has_more field; the model list is incomplete"
            ),
            None => bail!(
                "The endpoint did not report whether more models follow; the model list is incomplete"
            ),
        }
        let next = match value.get("last_id") {
            Some(Value::String(id)) if !id.trim().is_empty() => id.trim().to_owned(),
            Some(Value::String(_)) | None => bail!(
                "The endpoint reported more models but returned no pagination cursor; the model list is incomplete"
            ),
            Some(_) => bail!(
                "The endpoint returned a pagination cursor that is not a string; the model list is incomplete"
            ),
        };
        if !seen.insert(next.clone()) {
            // The cursor is an endpoint token; do not print it.
            bail!("The endpoint repeated a pagination cursor; the model list is incomplete");
        }
        cursor = Some(next);
    }
    bail!("The model list did not finish after {MAX_PAGES} pages")
}

/// Gemini pages with `pageToken` and reports the next one as `nextPageToken`.
async fn list_gemini(client: &ListingClient, url: &str, api_key: &str) -> Result<Vec<ListedModel>> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    let mut token: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let page = match &token {
            Some(token) => page_url(
                url,
                &[("pageSize", PAGE_SIZE), ("pageToken", token)],
                api_key,
            )?,
            None => page_url(url, &[("pageSize", PAGE_SIZE)], api_key)?,
        };
        let value = get_page(client, page, Auth::Gemini, api_key).await?;
        models.extend(listed_models(
            model_entries(&value, &["models"])?,
            IdField::GeminiResource,
        )?);
        // An absent token is the last page; any other type is a malformed
        // response, not an ending.
        let next = match value.get("nextPageToken") {
            None | Some(Value::Null) => return finish(models),
            Some(Value::String(token)) if token.trim().is_empty() => return finish(models),
            Some(Value::String(token)) => token.trim().to_owned(),
            Some(_) => bail!(
                "The endpoint returned a non-string nextPageToken; the model list is incomplete"
            ),
        };
        if !seen.insert(next.clone()) {
            // The token is an endpoint value; do not print it.
            bail!("The endpoint repeated a pagination token; the model list is incomplete");
        }
        token = Some(next);
    }
    bail!("The model list did not finish after {MAX_PAGES} pages")
}

/// OpenAI-compatible list endpoints normally return every model. If one says
/// otherwise, its cursor is unknown, so the list is incomplete and must not be
/// used for a destructive sync.
fn ensure_single_page(value: &Value) -> Result<()> {
    match value.get("has_more") {
        None | Some(Value::Bool(false)) => {}
        Some(Value::Bool(true)) => bail!(
            "The endpoint reported more models than one page; its pagination is not supported, so the model list would be incomplete"
        ),
        Some(_) => bail!(
            "The endpoint returned a non-boolean has_more field; the model list would be incomplete"
        ),
    }
    for field in ["next", "next_page_token", "nextPageToken"] {
        match value.get(field) {
            None | Some(Value::Null) => {}
            Some(Value::String(cursor)) if cursor.trim().is_empty() => {}
            Some(Value::String(_)) => bail!(
                "The endpoint reported more models than one page; its pagination is not supported, so the model list would be incomplete"
            ),
            Some(_) => bail!(
                "The endpoint returned a {field} pagination cursor that is not a string; the model list would be incomplete"
            ),
        }
    }
    Ok(())
}

/// Fetches the model entries a provider advertises, including declared context
/// limits and image input support, sorted and de-duplicated by model ID.
/// Every page is read before anything is returned, so a partial list is never
/// mistaken for the complete one.
///
/// `protocol` is the same value saved in `provider_type`: `openai`,
/// `responses`, `anthropic` or `gemini`.
pub async fn list_models_detailed(
    protocol: &str,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<ListedModel>> {
    list_models_with_check(protocol, base_url, api_key, || Ok(())).await
}

/// Check the caller's admission policy immediately before each HTTP dispatch,
/// including continuation pages. A refusal is not a transport failure.
pub async fn list_models_with_check(
    protocol: &str,
    base_url: &str,
    api_key: &str,
    before_send: fn() -> std::io::Result<()>,
) -> Result<Vec<ListedModel>> {
    let (url, auth) = endpoint(protocol, base_url);
    let http = Client::builder()
        .timeout(LIST_TIMEOUT)
        .build()
        .context("Could not create the HTTP client")?;
    let client = ListingClient { http, before_send };
    match auth {
        Auth::Bearer => {
            let value = get_page(&client, page_url(&url, &[], api_key)?, auth, api_key).await?;
            ensure_single_page(&value)?;
            let entries = model_entries(&value, &["data", "models"])?;
            finish(listed_models(entries, IdField::OpenAi)?)
        }
        Auth::Anthropic => list_anthropic(&client, &url, api_key).await,
        Auth::Gemini => list_gemini(&client, &url, api_key).await,
    }
}

/// Fetches the model IDs a provider advertises, sorted and de-duplicated.
/// Every page is read before anything is returned, so a partial list is never
/// mistaken for the complete one.
///
/// `protocol` is the same value saved in `provider_type`: `openai`,
/// `anthropic` or `gemini`.
pub async fn list_models(protocol: &str, base_url: &str, api_key: &str) -> Result<Vec<String>> {
    Ok(list_models_detailed(protocol, base_url, api_key)
        .await?
        .into_iter()
        .map(|model| model.id)
        .collect())
}

/// The effect of replacing a saved model list with the IDs the endpoint
/// advertises.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ModelSync {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub kept: Vec<String>,
}

/// Keeps every saved model the endpoint still advertises, with its local
/// settings, and appends new IDs in upstream order. Duplicate upstream IDs are
/// collapsed. `new_model` supplies the template for an ID the provider did not
/// have before; new models start enabled.
pub fn apply_upstream(
    existing: &[ModelConfig],
    upstream: &[String],
    new_model: impl Fn(&str) -> ModelConfig,
) -> (Vec<ModelConfig>, ModelSync) {
    let mut ordered: Vec<&str> = Vec::new();
    let mut seen = HashSet::new();
    for id in upstream {
        // IDs arrive validated; never trim or rewrite them into new IDs.
        if !id.is_empty() && seen.insert(id.as_str()) {
            ordered.push(id.as_str());
        }
    }
    let wanted: HashSet<&str> = ordered.iter().copied().collect();
    let mut models = Vec::with_capacity(ordered.len());
    let mut local = HashSet::new();
    let mut sync = ModelSync::default();
    for model in existing {
        if !local.insert(model.id.as_str()) {
            continue;
        }
        if wanted.contains(model.id.as_str()) {
            sync.kept.push(model.id.clone());
            models.push(model.clone());
        } else {
            sync.removed.push(model.id.clone());
        }
    }
    for id in ordered {
        if local.contains(id) {
            continue;
        }
        let mut model = new_model(id);
        model.id = id.to_owned();
        model.enabled = true;
        sync.added.push(id.to_owned());
        models.push(model);
    }
    (models, sync)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::HeaderMap, response::IntoResponse, routing::get, Json, Router};

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{address}")
    }

    fn model_route(protocol: &str) -> &'static str {
        if protocol == "gemini" {
            "/v1beta/models"
        } else {
            "/v1/models"
        }
    }

    /// Serves one body for the protocol's list path and returns the base URL.
    async fn serve_listing(protocol: &str, body: Value) -> String {
        let route = model_route(protocol);
        let router = Router::new().route(
            route,
            get(move || {
                let body = body.clone();
                async move { Json(body) }
            }),
        );
        serve(router).await
    }

    async fn query_error(protocol: &str, body: Value) -> String {
        let route = model_route(protocol);
        let router = Router::new().route(
            route,
            get(move || {
                let body = body.clone();
                async move { Json(body) }
            }),
        );
        let base = serve(router).await;
        format!(
            "{:#}",
            list_models(protocol, &base, "fixture-key")
                .await
                .unwrap_err()
        )
    }

    #[test]
    fn imports_modalities_without_collapsing_to_vision() {
        use serde_json::json;
        for entry in [
            json!({"architecture":{"input_modalities":["text","image","application/pdf","audio/wav","video/mp4"]}}),
            json!({"supportedInputModalities":["TEXT","IMAGE","DOCUMENT","AUDIO","VIDEO","audio"]}),
        ] {
            assert_eq!(
                parse_input(&entry).unwrap(),
                ["text", "image", "pdf", "audio", "video"]
            );
        }
        assert!(parse_input(&json!({"id":"unknown"})).is_none());
    }

    #[tokio::test]
    async fn openai_listing_uses_bearer_auth_and_removes_duplicates() {
        let router = Router::new().route(
            "/v1/models",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer fixture-key");
                Json(serde_json::json!({
                    "object": "list",
                    "data": [{"id": "model-b"}, {"id": "model-a"}, {"id": "model-b"}],
                }))
            }),
        );
        let base = serve(router).await;
        let models = list_models("openai", &format!("{base}/v1"), "fixture-key")
            .await
            .unwrap();
        assert_eq!(models, ["model-a", "model-b"]);
        let responses = list_models("responses", &format!("{base}/v1/responses"), "fixture-key")
            .await
            .unwrap();
        assert_eq!(responses, models);
    }

    #[tokio::test]
    async fn anthropic_listing_sends_the_api_key_and_version() {
        let router = Router::new().route(
            "/v1/models",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers["x-api-key"], "fixture-key");
                assert_eq!(headers["anthropic-version"], "2023-06-01");
                Json(serde_json::json!({"data": [{"id": "claude-fixture"}], "has_more": false}))
            }),
        );
        let base = serve(router).await;
        let models = list_models("anthropic", &base, "fixture-key")
            .await
            .unwrap();
        assert_eq!(models, ["claude-fixture"]);
    }

    #[tokio::test]
    async fn gemini_listing_strips_the_models_prefix() {
        let router = Router::new().route(
            "/v1beta/models",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers["x-goog-api-key"], "fixture-key");
                Json(serde_json::json!({"models": [{"name": "models/gemini-fixture"}]}))
            }),
        );
        let base = serve(router).await;
        let models = list_models("gemini", &base, "fixture-key").await.unwrap();
        assert_eq!(models, ["gemini-fixture"]);
    }

    #[tokio::test]
    async fn listing_failures_explain_the_status() {
        let router = Router::new().route(
            "/v1/models",
            get(|| async {
                (
                    axum::http::StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({"error": "invalid key"})),
                )
            }),
        );
        let base = serve(router).await;
        let error = list_models("openai", &base, "bad-key").await.unwrap_err();
        assert!(error.to_string().contains("401"), "{error:#}");
        assert!(matches!(
            connection_rejected(&error),
            Some(ConnectionRejected::Credential(_))
        ));
    }

    #[tokio::test]
    async fn an_unreachable_address_or_missing_list_is_classified() {
        // Nothing listens on the port once the listener is dropped.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        drop(listener);
        let error = list_models("openai", &base, "fixture-key")
            .await
            .unwrap_err();
        assert!(matches!(
            connection_rejected(&error),
            Some(ConnectionRejected::Unreachable(_))
        ));
        // An endpoint without a model list does not reject the connection.
        let router = Router::new().route(
            "/v1/models",
            get(|| async {
                (
                    axum::http::StatusCode::NOT_FOUND,
                    Json(serde_json::json!({})),
                )
            }),
        );
        let base = serve(router).await;
        let error = list_models("openai", &base, "fixture-key")
            .await
            .unwrap_err();
        assert!(connection_rejected(&error).is_none(), "{error:#}");
    }

    #[tokio::test]
    async fn web_page_answers_are_reported_without_their_html() {
        let router = Router::new().route(
            "/v1/models",
            get(|| async {
                (
                    axum::http::StatusCode::NOT_FOUND,
                    [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<!DOCTYPE html><html lang=\"en\"><body>not found</body></html>",
                )
            }),
        );
        let base = serve(router).await;
        let error = list_models("openai", &base, "fixture-key")
            .await
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("web page"), "{message}");
        assert!(!message.contains("<html"), "{message}");
        assert!(!message.contains("DOCTYPE"), "{message}");
    }

    #[test]
    fn html_detection_accepts_content_type_or_body() {
        assert!(is_web_page("{}", Some("text/html; charset=utf-8")));
        assert!(is_web_page("  <!doctype HTML><html>", None));
        assert!(is_web_page("<html><body></body></html>", None));
        assert!(!is_web_page(r#"{"data":[]}"#, Some("application/json")));
    }

    use axum::extract::Query;
    use std::collections::HashMap;

    #[tokio::test]
    async fn anthropic_listing_reads_every_page() {
        let router = Router::new().route(
            "/v1/models",
            get(|Query(query): Query<HashMap<String, String>>| async move {
                assert_eq!(query.get("limit").map(String::as_str), Some("1000"));
                match query.get("after_id").map(String::as_str) {
                    None => Json(serde_json::json!({
                        "data": [{"id": "claude-a"}, {"id": "claude-b"}],
                        "has_more": true,
                        "last_id": "claude-b",
                    })),
                    Some("claude-b") => Json(serde_json::json!({
                        "data": [{"id": "claude-c"}],
                        "has_more": false,
                        "last_id": "claude-c",
                    })),
                    Some(other) => panic!("unexpected cursor {other}"),
                }
            }),
        );
        let base = serve(router).await;
        let models = list_models("anthropic", &base, "fixture-key")
            .await
            .unwrap();
        assert_eq!(models, ["claude-a", "claude-b", "claude-c"]);
    }

    #[tokio::test]
    async fn admission_is_checked_on_every_page() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        let base = serve_listing(
            "anthropic",
            serde_json::json!({"data":[{"id":"first"}], "has_more":true, "last_id":"first"}),
        )
        .await;
        let error = list_models_with_check("anthropic", &base, "fixture-key", || {
            if CALLS.fetch_add(1, Ordering::Relaxed) == 0 {
                Ok(())
            } else {
                Err(std::io::ErrorKind::PermissionDenied.into())
            }
        })
        .await
        .unwrap_err();
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert!(connection_rejected(&error).is_none());
    }

    #[tokio::test]
    async fn anthropic_listing_rejects_a_cursor_that_repeats() {
        let router = Router::new().route(
            "/v1/models",
            get(|| async {
                Json(serde_json::json!({
                    "data": [{"id": "claude-a"}],
                    "has_more": true,
                    "last_id": "same-cursor",
                }))
            }),
        );
        let base = serve(router).await;
        let error = format!(
            "{:#}",
            list_models("anthropic", &base, "fixture-key")
                .await
                .unwrap_err()
        );
        assert!(error.contains("repeated a pagination cursor"), "{error}");
        assert!(!error.contains("same-cursor"), "{error}");
    }

    #[tokio::test]
    async fn anthropic_listing_rejects_a_missing_cursor() {
        let router = Router::new().route(
            "/v1/models",
            get(|| async {
                Json(serde_json::json!({"data": [{"id": "claude-a"}], "has_more": true}))
            }),
        );
        let base = serve(router).await;
        let error = list_models("anthropic", &base, "fixture-key")
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("no pagination cursor"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn gemini_listing_reads_every_page() {
        let router = Router::new().route(
            "/v1beta/models",
            get(|Query(query): Query<HashMap<String, String>>| async move {
                assert_eq!(query.get("pageSize").map(String::as_str), Some("1000"));
                match query.get("pageToken").map(String::as_str) {
                    None => Json(serde_json::json!({
                        "models": [{"name": "models/gemini-a"}],
                        "nextPageToken": "page-2",
                    })),
                    Some("page-2") => Json(serde_json::json!({
                        "models": [{"name": "models/gemini-b"}],
                    })),
                    Some(other) => panic!("unexpected token {other}"),
                }
            }),
        );
        let base = serve(router).await;
        let models = list_models("gemini", &base, "fixture-key").await.unwrap();
        assert_eq!(models, ["gemini-a", "gemini-b"]);
    }

    #[tokio::test]
    async fn gemini_listing_rejects_a_repeated_token() {
        let router = Router::new().route(
            "/v1beta/models",
            get(|| async {
                Json(serde_json::json!({
                    "models": [{"name": "models/gemini-a"}],
                    "nextPageToken": "same-token",
                }))
            }),
        );
        let base = serve(router).await;
        let error = format!(
            "{:#}",
            list_models("gemini", &base, "fixture-key")
                .await
                .unwrap_err()
        );
        assert!(error.contains("repeated a pagination token"), "{error}");
        assert!(!error.contains("same-token"), "{error}");
    }

    #[tokio::test]
    async fn an_empty_list_is_an_error() {
        let router = Router::new().route(
            "/v1/models",
            get(|| async { Json(serde_json::json!({"data": []})) }),
        );
        let base = serve(router).await;
        let error = list_models("openai", &base, "fixture-key")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no models"), "{error:#}");
    }

    #[tokio::test]
    async fn a_non_json_body_is_reported_without_the_whole_payload() {
        let router = Router::new().route(
            "/v1/models",
            get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    "this is not json",
                )
            }),
        );
        let base = serve(router).await;
        let error = list_models("openai", &base, "fixture-key")
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("not JSON"), "{error:#}");
    }

    #[tokio::test]
    async fn a_hanging_endpoint_is_aborted_by_the_query_timeout() {
        // The CLI applies one total timeout to the whole query, as here.
        let router = Router::new().route(
            "/v1/models",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Json(serde_json::json!({"data": [{"id": "late"}]}))
            }),
        );
        let base = serve(router).await;
        let result = tokio::time::timeout(
            Duration::from_millis(200),
            list_models("openai", &base, "fixture-key"),
        )
        .await;
        assert!(
            result.is_err(),
            "the query must be cancellable by its timeout"
        );
    }

    #[tokio::test]
    async fn a_failed_page_aborts_the_whole_query() {
        let router = Router::new().route(
            "/v1/models",
            get(|Query(query): Query<HashMap<String, String>>| async move {
                match query.get("after_id").map(String::as_str) {
                    None => (
                        axum::http::StatusCode::OK,
                        Json(serde_json::json!({
                            "data": [{"id": "claude-a"}],
                            "has_more": true,
                            "last_id": "page-2",
                        })),
                    )
                        .into_response(),
                    _ => (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error": "page failed"})),
                    )
                        .into_response(),
                }
            }),
        );
        let base = serve(router).await;
        let error = list_models("anthropic", &base, "fixture-key")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("500"), "{error:#}");
    }

    #[tokio::test]
    async fn an_openai_page_that_reports_more_is_rejected() {
        let router = Router::new().route(
            "/v1/models",
            get(|| async {
                Json(serde_json::json!({
                    "data": [{"id": "model-a"}],
                    "has_more": true,
                }))
            }),
        );
        let base = serve(router).await;
        let error = list_models("openai", &base, "fixture-key")
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("pagination is not supported"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn an_unusable_entry_aborts_the_whole_list() {
        for entry in [
            serde_json::json!({"id": 42}),
            serde_json::json!({"id": ""}),
            serde_json::json!({"id": "with space"}),
            serde_json::json!({"id": "provider::model"}),
            serde_json::json!({"display_name": "no id at all"}),
            serde_json::json!({"id": null, "slug": "not-a-replacement"}),
            serde_json::json!({"slug": 42}),
            serde_json::json!({"slug": ""}),
            serde_json::json!({"slug": "with space"}),
            serde_json::json!({"slug": "provider::model"}),
        ] {
            let body = serde_json::json!({"data": [{"id": "keep"}, entry]});
            let error = query_error("openai", body).await;
            assert!(error.contains("model list is incomplete"), "{error}");
        }
    }

    #[tokio::test]
    async fn anthropic_requires_a_boolean_has_more() {
        for body in [
            serde_json::json!({"data": [{"id": "claude-a"}], "has_more": "true"}),
            serde_json::json!({"data": [{"id": "claude-a"}]}),
        ] {
            let error = query_error("anthropic", body).await;
            assert!(error.contains("incomplete"), "{error}");
        }
    }

    #[tokio::test]
    async fn gemini_rejects_a_non_string_page_token() {
        let error = query_error(
            "gemini",
            serde_json::json!({"models": [{"name": "models/gemini-a"}], "nextPageToken": 42}),
        )
        .await;
        assert!(error.contains("nextPageToken"), "{error}");
    }

    #[tokio::test]
    async fn openai_rejects_malformed_pagination_metadata() {
        for body in [
            serde_json::json!({"data": [{"id": "model-a"}], "has_more": "yes"}),
            serde_json::json!({"data": [{"id": "model-a"}], "next": 42}),
        ] {
            let error = query_error("openai", body).await;
            assert!(error.contains("incomplete"), "{error}");
        }
    }

    #[tokio::test]
    async fn a_missing_list_error_does_not_repeat_the_api_key() {
        let error = query_error(
            "openai",
            serde_json::json!({"error": "invalid key fixture-key"}),
        )
        .await;
        assert!(!error.contains("fixture-key"), "{error}");
        assert!(error.contains("no model list"), "{error}");
    }

    #[tokio::test]
    async fn model_ids_keep_the_protocol_meaning() {
        assert_eq!(
            list_models(
                "openai",
                &serve_listing(
                    "openai",
                    serde_json::json!({"data": [{"id": "models/keep"}]})
                )
                .await,
                "fixture-key"
            )
            .await
            .unwrap(),
            ["models/keep"],
            "OpenAI and Responses IDs are saved verbatim"
        );
        assert_eq!(
            list_models(
                "anthropic",
                &serve_listing(
                    "anthropic",
                    serde_json::json!({"data": [{"id": "models/keep"}], "has_more": false})
                )
                .await,
                "fixture-key"
            )
            .await
            .unwrap(),
            ["models/keep"],
            "Anthropic IDs are saved verbatim"
        );
        assert_eq!(
            list_models(
                "gemini",
                &serve_listing(
                    "gemini",
                    serde_json::json!({"models": [{"name": "models/gemini-a"}]})
                )
                .await,
                "fixture-key"
            )
            .await
            .unwrap(),
            ["gemini-a"],
            "only a Gemini resource name loses its models/ prefix"
        );
    }

    #[tokio::test]
    async fn a_repeated_cursor_is_not_repeated_in_the_error() {
        let error = query_error(
            "anthropic",
            serde_json::json!({
                "data": [{"id": "claude-a"}],
                "has_more": true,
                "last_id": "secret-cursor-token",
            }),
        )
        .await;
        assert!(error.contains("repeated"), "{error}");
        assert!(!error.contains("secret-cursor-token"), "{error}");
    }

    #[test]
    fn display_url_hides_userinfo_and_query_values() {
        assert_eq!(
            display_url(
                "https://user:pass@example.com/v1/models?after_id=cursor",
                "fixture-key"
            ),
            "https://example.com/v1/models"
        );
        assert_eq!(
            display_url("not a url?token=secret", "fixture-key"),
            "not a url"
        );
    }

    #[test]
    fn display_url_redacts_a_key_in_the_path_in_every_encoding() {
        let key = "fixture-key/with+special";
        let path_forms = [
            key.to_owned(),
            urlencoding::encode(key).into_owned(),
            key.replace('/', "%2F"),
        ];
        for form in path_forms {
            let shown = display_url(&format!("https://example.com/{form}/v1/models"), key);
            assert!(!shown.contains(&form), "leaked {form} in {shown}");
            assert!(shown.contains("[redacted]"), "{shown}");
        }
    }

    #[tokio::test]
    async fn an_encoded_key_in_an_error_body_is_redacted() {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine as _;
        let key = "fixture-secret-key";
        let encoded = [
            urlencoding::encode(key).into_owned(),
            key.replace('-', "%2D"),
            STANDARD.encode(key),
        ];
        let body = format!("rejected credential: {key} {}", encoded.join(" "));
        let router = Router::new().route(
            "/v1/models",
            get(move || {
                let body = body.clone();
                async move { (axum::http::StatusCode::UNAUTHORIZED, body) }
            }),
        );
        let base = serve(router).await;
        let error = format!("{:#}", list_models("openai", &base, key).await.unwrap_err());
        assert!(!error.contains(key), "{error}");
        for form in encoded {
            assert!(!error.contains(&form), "leaked {form} in {error}");
        }
        assert!(error.contains("redacted"), "{error}");
    }

    #[tokio::test]
    async fn a_key_in_the_endpoint_path_is_redacted_in_an_unreachable_error() {
        let key = "fixture-path-key";
        let error = format!(
            "{:#}",
            list_models(
                "openai",
                &format!("http://127.0.0.1:1/{key}/v1?token=cursor"),
                key
            )
            .await
            .unwrap_err()
        );
        assert!(error.contains("127.0.0.1:1"), "{error}");
        assert!(!error.contains(key), "{error}");
        assert!(!error.contains("cursor"), "{error}");
        assert!(error.contains("[redacted]"), "{error}");
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_does_not_print_the_url_query() {
        let error = format!(
            "{:#}",
            list_models(
                "openai",
                "http://127.0.0.1:1/v1?token=secret",
                "fixture-key"
            )
            .await
            .unwrap_err()
        );
        assert!(error.contains("127.0.0.1:1"), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }

    #[tokio::test]
    async fn a_missing_model_list_is_an_error() {
        let router = Router::new().route(
            "/v1/models",
            get(|| async { Json(serde_json::json!({"object": "list"})) }),
        );
        let base = serve(router).await;
        let error = list_models("openai", &base, "fixture-key")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no model list"), "{error:#}");
    }

    #[tokio::test]
    async fn errors_never_repeat_the_api_key() {
        let router = Router::new().route(
            "/v1/models",
            get(|headers: HeaderMap| async move {
                let echoed = headers["authorization"].to_str().unwrap_or_default();
                (
                    axum::http::StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({"error": format!("invalid credential {echoed}")})),
                )
            }),
        );
        let base = serve(router).await;
        let error = format!(
            "{:#}",
            list_models("openai", &base, "fixture-secret-key")
                .await
                .unwrap_err()
        );
        assert!(!error.contains("fixture-secret-key"), "{error}");
        assert!(error.contains("redacted"), "{error}");
    }

    fn saved(id: &str, name: &str, context: Option<u32>, enabled: bool) -> ModelConfig {
        ModelConfig {
            id: id.into(),
            name: name.into(),
            enabled,
            max_tokens: Some(4096),
            input: Some(vec!["text".into(), "image".into()]),
            catalog_input: None,
            image_mode: None,
            pdf_text_only: false,
            api: None,
            supports_tools: true,
            supports_streaming: true,
            context_window: context,
            cost_per_1k_input: None,
            cost_per_1k_output: None,
            reasoning: None,
            thinking_level_map: None,
            reasoning_replay: None,
        }
    }

    fn template(id: &str) -> ModelConfig {
        saved(id, id, None, false)
    }

    #[test]
    fn upstream_sync_keeps_local_settings_and_reports_every_change() {
        let existing = [
            saved("kept", "My name", Some(1234), false),
            saved("gone", "gone", None, true),
        ];
        let upstream = ["kept".to_owned(), "new".to_owned()];
        let (models, sync) = apply_upstream(&existing, &upstream, template);
        assert_eq!(sync.kept, ["kept"]);
        assert_eq!(sync.removed, ["gone"]);
        assert_eq!(sync.added, ["new"]);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].name, "My name");
        assert_eq!(models[0].context_window, Some(1234));
        assert!(!models[0].enabled, "a kept model keeps its local switch");
        assert_eq!(models[1].id, "new");
        assert!(models[1].enabled, "a new model starts enabled");
    }

    #[test]
    fn upstream_sync_dedupes_upstream_and_local_ids() {
        let existing = [
            saved("a", "a", None, true),
            saved("a", "duplicate", None, true),
        ];
        let upstream = ["b".to_owned(), "b".to_owned(), "a".to_owned()];
        let (models, sync) = apply_upstream(&existing, &upstream, template);
        assert_eq!(sync.kept, ["a"]);
        assert_eq!(sync.removed, Vec::<String>::new());
        assert_eq!(sync.added, ["b"]);
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
    }

    #[test]
    fn reasoning_declarations_roundtrip_without_overwriting_user_choices() {
        use serde_json::json;
        let mut config = template("custom");
        let mut raw = serde_json::to_value(&config).unwrap();
        assert!(raw.get("reasoning").is_none() && raw.get("thinkingLevelMap").is_none());
        raw["thinking_level_map"] = json!({"high": "strong", "xhigh": null});
        config = serde_json::from_value(raw).unwrap();
        let listing = listed_model(
            &json!({"id":"custom", "reasoning":false, "supported_reasoning_efforts":["low"]}),
            IdField::OpenAi,
            0,
        )
        .unwrap();
        listing.merge_reasoning_into(&mut config);
        assert_eq!(config.reasoning, None);
        let saved = serde_json::to_value(&config).unwrap();
        assert_eq!(
            saved["thinkingLevelMap"],
            json!({"high":"strong", "xhigh":null})
        );
        assert!(saved.get("thinking_level_map").is_none());
        let mut disabled = template("custom");
        listing.merge_reasoning_into(&mut disabled);
        assert_eq!(disabled.reasoning, Some(false));
        assert_eq!(
            disabled.thinking_level_map.unwrap()["low"].as_deref(),
            Some("low")
        );
    }

    #[test]
    fn reasoning_lists_distinguish_unknown_disabled_and_explicit_mappings() {
        use serde_json::json;
        assert_eq!(
            parse_reasoning(&json!({"supported_reasoning_efforts":[]})),
            (None, None)
        );
        assert_eq!(
            parse_reasoning(&json!({"capabilities":{"reasoning":false}})),
            (Some(false), None)
        );
        let (_, levels) =
            parse_reasoning(&json!({"supported_reasoning_efforts":["none", "LOW", "bogus", 1]}));
        assert_eq!(json!(levels), json!({"off":"none", "low":"LOW"}));
        let (_, levels) = parse_reasoning(
            &json!({"thinkingLevelMap":{"high":"strong", "max":null}, "supported_reasoning_efforts":["max"]}),
        );
        assert_eq!(json!(levels), json!({"high":"strong", "max":null}));
    }

    #[test]
    fn discovery_token_rejects_invalid_limits() {
        use serde_json::json;
        for invalid in [
            json!(0),
            json!(-1),
            json!("NaN"),
            json!(4294967296_u64),
            json!("1.1"),
        ] {
            assert!(discovery_token(&invalid).is_none());
        }
    }

    #[tokio::test]
    async fn responses_lists_codex_slugs_without_replacing_existing_ids() {
        use serde_json::json;
        let body = json!({"models": [
            {"slug": "glm-5.4", "display_name": "GLM 5.4",
             "context_window": 128000, "max_context_window": 256000,
             "input_modalities": ["text", "image"],
             "supported_reasoning_levels": [
                 {"effort": "none"}, {"effort": "high", "description": "High"},
                 "LOW", {"effort": "unknown"}, {"effort": 1}
             ]},
            {"id": "a", "name": "A", "slug": "alias"},
            {"name": "b", "slug": "alias", "max_context_window": 64000},
            {"slug": "a"}
        ]});
        let base = serve_listing("responses", body).await;
        let models = list_models_detailed("responses", &base, "fixture-key")
            .await
            .unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "a");
        assert_eq!(models[1].id, "b");
        assert_eq!(models[1].context_window, Some(64000));
        let glm = &models[2];
        assert_eq!(glm.id, "glm-5.4");
        assert_eq!(glm.name.as_deref(), Some("GLM 5.4"));
        assert_eq!(glm.context_window, Some(128000));
        assert_eq!(glm.input.as_deref().unwrap(), ["text", "image"]);
        assert_eq!(glm.reasoning, Some(true));
        assert_eq!(glm.capabilities, ["reasoning"]);
        assert_eq!(
            json!(glm.thinking_level_map),
            json!({"off":"none", "low":"LOW", "high":"high"})
        );
    }

    #[test]
    fn codex_levels_respect_explicit_declarations_and_ignore_unknowns() {
        use serde_json::json;
        let mut entry = json!({"supported_reasoning_levels": [{"effort":"future"}, null]});
        assert_eq!(parse_reasoning(&entry), (None, None));
        entry["supported_reasoning_levels"] = json!([{"effort":"high"}]);
        entry["reasoning"] = json!(false);
        assert_eq!(parse_reasoning(&entry).0, Some(false));
        entry["thinkingLevelMap"] = json!({"low":"small"});
        assert_eq!(json!(parse_reasoning(&entry).1), json!({"low":"small"}));
    }

    #[tokio::test]
    async fn detailed_listing_parses_limits_modalities_and_capabilities() {
        let body = serde_json::json!({
            "data": [
                {
                    "id": "beam-free"
                },
                {
                    "id": "deepseek-v4-pro",
                    "name": "DeepSeek V4 Pro",
                    "limit": { "context": 1_000_000, "output": 384_000 },
                    "modalities": { "input": ["text"] }
                },
                {
                    "id": "claude-haiku-5-5",
                    "limit": { "context": 1_000_000, "output": 128_000 },
                    "modalities": { "input": ["text", "image"] },
                    "capabilities": { "reasoning": { "supported": true, "effort": ["none", "minimal", "high"] }, "tool_use": true }
                }
            ]
        });
        let base = serve_listing("responses", body).await;
        let models = list_models_detailed("responses", &base, "fixture-key")
            .await
            .unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].id, "beam-free");
        assert_eq!(models[0].context_window, None);
        assert_eq!(models[0].max_tokens, None);
        assert_eq!(models[0].input, None);
        assert!(models[0].capabilities.is_empty());

        assert_eq!(models[1].id, "claude-haiku-5-5");
        assert_eq!(models[1].context_window, Some(1_000_000));
        assert_eq!(models[1].max_tokens, Some(128_000));
        assert!(models[1]
            .input
            .as_ref()
            .unwrap()
            .iter()
            .any(|t| t == "image"));
        assert_eq!(models[1].capabilities, ["reasoning", "tools"]);
        assert_eq!(models[1].reasoning, Some(true));
        assert_eq!(
            serde_json::json!(models[1].thinking_level_map),
            serde_json::json!({"off":"none", "minimal":"minimal", "high":"high"})
        );

        assert_eq!(models[2].id, "deepseek-v4-pro");
        assert_eq!(models[2].name.as_deref(), Some("DeepSeek V4 Pro"));
        assert_eq!(models[2].context_window, Some(1_000_000));
        assert_eq!(models[2].max_tokens, Some(384_000));
        assert_eq!(models[2].input.as_ref().unwrap(), &["text"]);
        assert!(models[2].capabilities.is_empty());
    }

    #[test]
    fn opencode_host_detection_matches_opencode_domains() {
        assert!(is_opencode_host(
            &reqwest::Url::parse("https://opencode.ai/inference/go/openai/v1/models").unwrap()
        ));
        assert!(is_opencode_host(
            &reqwest::Url::parse("https://api.opencode.ai/v1/models").unwrap()
        ));
        assert!(!is_opencode_host(
            &reqwest::Url::parse("https://api.deepseek.com/v1/models").unwrap()
        ));
    }
}
