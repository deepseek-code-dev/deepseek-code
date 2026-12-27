use super::super::AppState;
use crate::config::{ModelConfig, ProviderConfig};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::{get, patch, post},
    Json, Router,
};
use serde_json::{json, Value};

mod third_party;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;
fn fail(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}
fn bad(message: impl ToString) -> (StatusCode, Json<Value>) {
    fail(StatusCode::BAD_REQUEST, message)
}
fn io_error(e: impl ToString) -> (StatusCode, Json<Value>) {
    fail(StatusCode::INTERNAL_SERVER_ERROR, e)
}
fn model_json(m: &ModelConfig) -> Value {
    let catalog = m.catalog_input.clone().or_else(|| {
        crate::native_engine::provider_manager::catalog_input_for(&m.id, m.api.as_deref())
    });
    let mut result = json!({"id":m.id,"name":m.name,"enabled":m.enabled,"contextWindow":m.context_window,"maxTokens":m.max_tokens,"input":m.input,"inputTypes":catalog,"imageMode":m.image_mode,"pdfTextOnly":m.pdf_text_only,"api":m.api});
    if let Some(enabled) = m.reasoning {
        result["reasoning"] = json!(enabled);
    }
    if let Some(levels) = &m.thinking_level_map {
        result["thinkingLevelMap"] = json!(levels);
    }
    result
}
fn infer_transport_fields(p: &ProviderConfig) -> (&'static str, String) {
    let model_api = p.models.iter().find_map(|m| m.api.as_deref());
    let protocol = match crate::native_engine::provider_manager::saved_api(p, model_api) {
        Some(value) => value,
        _ => match p.provider_type.as_str() {
            "anthropic" => "anthropic-messages".to_string(),
            "gemini" => "google-generative-ai".to_string(),
            _ => "openai-completions".to_string(),
        },
    };
    let api = match protocol.as_str() {
        "openai-responses" | "openai-codex-responses" | "azure-openai-responses" => {
            "openai-responses"
        }
        "anthropic-messages" => "anthropic-messages",
        "google-generative-ai" | "google-vertex" => "google-generative-ai",
        _ => "openai-completions",
    };
    (api, protocol)
}
/// The protocols a provider's models can use.
const PROTOCOLS: [&str; 8] = [
    "openai-responses",
    "openai-codex-responses",
    "azure-openai-responses",
    "openai-completions",
    "mistral-conversations",
    "anthropic-messages",
    "google-generative-ai",
    "google-vertex",
];

/// The catalog entry that carries a custom provider's requests. `None` is the
/// direct client, which speaks one protocol: the one of the provider's type.
fn custom_transport(base_url: &str, protocols: &[&str]) -> Option<&'static str> {
    let responses = |protocol: &&str| protocol.ends_with("responses");
    match protocols {
        ["google-generative-ai" | "google-vertex"] => Some("google"),
        ["mistral-conversations"] => Some("mistral"),
        ["openai-completions" | "anthropic-messages"] | [] => None,
        // The catalog transport follows each model's own protocol.
        _ if !protocols.iter().any(responses) => Some("openai"),
        _ if !base_url.contains("opencode.ai") => Some("openai"),
        _ if base_url.contains("opencode.ai/inference/")
            && !base_url.contains("opencode.ai/inference/go/") =>
        {
            Some("opencode")
        }
        _ => Some("opencode-go"),
    }
}
fn provider_json(p: &ProviderConfig) -> Value {
    let (api, protocol) = infer_transport_fields(p);
    json!({"id":p.id,"name":p.name,"baseUrl":p.base_url,"apiKey":p.api_key.clone().unwrap_or_default(),"format":p.provider_type,
        "api":api,"protocol":protocol,
        "category":p.settings.get("category").unwrap_or(&json!("custom")),"builtinId":p.settings.get("builtinId"),
        "models":p.models.iter().map(|m| {
            let mut model = model_json(m);
            model["api"] = json!(crate::native_engine::provider_manager::saved_api(p, m.api.as_deref()));
            model
        }).collect::<Vec<_>>(),"enabled":p.enabled,"supportsWebSearch":p.supports_web_search,
        "webSearchStrategy":p.web_search_strategy,"webSearchTestedAt":p.web_search_tested_at,"webSearchTestReason":p.web_search_test_reason})
}
fn token_limit(value: Option<&Value>) -> Result<Option<u32>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let n = v
                .as_u64()
                .filter(|n| *n > 0 && *n <= u32::MAX as u64)
                .ok_or("Token limit must be a positive integer")?;
            Ok(Some(n as u32))
        }
    }
}
fn parse_models(value: &Value, old: &[ModelConfig]) -> Result<Vec<ModelConfig>, String> {
    let list = value.as_array().ok_or("models must be an array")?;
    let mut seen = std::collections::HashSet::new();
    list.iter()
        .map(|v| {
            let id = v["id"].as_str().unwrap_or("").trim().to_string();
            if id.is_empty() || !seen.insert(id.clone()) {
                return Err("Model IDs must be nonempty and unique".into());
            }
            let previous = old.iter().find(|m| m.id == id);
            let list = |key: &str,
                        old: Option<Vec<String>>|
             -> Result<Option<Vec<String>>, String> {
                let Some(value) = v.get(key) else {
                    return Ok(old);
                };
                if value.is_null() {
                    return Ok(None);
                }
                let types: Vec<String> = serde_json::from_value(value.clone())
                    .map_err(|_| format!("{key} must be an array"))?;
                if types.is_empty()
                    || types.iter().any(|t| {
                        !crate::native_engine::provider_manager::INPUT_TYPES.contains(&t.as_str())
                    })
                {
                    return Err("Select valid input types".into());
                }
                Ok(Some(types))
            };
            let context_window = if v.get("contextWindow").is_some() {
                token_limit(v.get("contextWindow"))?
            } else {
                previous.and_then(|m| m.context_window)
            };
            let max_tokens = if v.get("maxTokens").is_some() {
                token_limit(v.get("maxTokens"))?
            } else {
                previous.and_then(|m| m.max_tokens)
            };
            if let (Some(context), Some(output)) = (context_window, max_tokens) {
                if output > context {
                    return Err("Max output tokens must not exceed context window".into());
                }
            }
            Ok(ModelConfig {
                id: id.clone(),
                name: v["name"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&id)
                    .to_string(),
                enabled: v["enabled"].as_bool().unwrap_or(true),
                max_tokens,
                context_window,
                input: list("input", previous.and_then(|m| m.input.clone()))?,
                catalog_input: list("inputTypes", previous.and_then(|m| m.catalog_input.clone()))?,
                pdf_text_only: v["pdfTextOnly"]
                    .as_bool()
                    .unwrap_or_else(|| previous.is_some_and(|m| m.pdf_text_only)),
                image_mode: match v.get("imageMode") {
                    None => previous.and_then(|m| m.image_mode.clone()),
                    Some(Value::Null) => None,
                    Some(Value::String(mode))
                        if matches!(mode.as_str(), "preserve" | "ocr_text") =>
                    {
                        Some(mode.clone())
                    }
                    Some(other) => return Err(format!("Unsupported image mode: {other}")),
                },
                api: v["api"]
                    .as_str()
                    .map(String::from)
                    .or_else(|| previous.and_then(|m| m.api.clone())),
                supports_tools: previous.map_or(true, |m| m.supports_tools),
                supports_streaming: true,
                cost_per_1k_input: previous.and_then(|m| m.cost_per_1k_input),
                cost_per_1k_output: previous.and_then(|m| m.cost_per_1k_output),
                reasoning: match v.get("reasoning") {
                    None => previous.and_then(|m| m.reasoning),
                    Some(Value::Null) => None,
                    Some(Value::Bool(enabled)) => Some(*enabled),
                    Some(_) => return Err("reasoning must be a boolean or null".into()),
                },
                thinking_level_map: match v
                    .get("thinkingLevelMap")
                    .or_else(|| v.get("thinking_level_map"))
                {
                    None => previous.and_then(|m| m.thinking_level_map.clone()),
                    Some(Value::Null) => None,
                    Some(value) => Some(
                        serde_json::from_value(value.clone())
                            .map_err(|_| "thinkingLevelMap must map levels to strings or null")?,
                    ),
                },
                reasoning_replay: previous.and_then(|m| m.reasoning_replay),
            })
        })
        .collect()
}
fn parse_provider(v: Value, old: Option<&ProviderConfig>) -> Result<ProviderConfig, String> {
    let mut p = old.cloned().unwrap_or(ProviderConfig {
        id: uuid::Uuid::new_v4().to_string(),
        name: String::new(),
        provider_type: "openai".into(),
        api_key: None,
        base_url: String::new(),
        models: vec![],
        enabled: true,
        is_default: false,
        settings: Default::default(),
        supports_web_search: false,
        web_search_strategy: None,
        web_search_tested_at: None,
        web_search_test_reason: None,
    });
    for (key, target) in [
        ("id", &mut p.id),
        ("name", &mut p.name),
        ("baseUrl", &mut p.base_url),
        ("format", &mut p.provider_type),
    ] {
        if let Some(s) = v.get(key).and_then(Value::as_str) {
            *target = s.trim().to_string();
        }
    }
    if p.id.is_empty()
        || !p
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        return Err(
            "Provider ID may contain letters, numbers, dots, underscores and hyphens".into(),
        );
    }
    if old.is_some_and(|old| old.id != p.id) {
        return Err("Provider ID cannot be changed after creation".into());
    }
    if p.name.is_empty() {
        return Err("Provider name is required".into());
    }
    if !["openai", "anthropic", "harness", "gemini"].contains(&p.provider_type.as_str()) {
        return Err("Unsupported protocol".into());
    }
    if let Some(key) = v.get("apiKey").and_then(Value::as_str) {
        p.api_key = Some(key.to_string());
    }
    if let Some(enabled) = v.get("enabled").and_then(Value::as_bool) {
        p.enabled = enabled;
    }
    if let Some(value) = v.get("webSearchStrategy") {
        let strategy = match value {
            Value::Null => None,
            Value::String(value) => {
                let strategy = match value.as_str() {
                    "openai" => "openai_native",
                    "anthropic" => "anthropic_native",
                    "deepseek" => "deepseek_native",
                    other => other,
                };
                if ![
                    "auto",
                    "openai_native",
                    "anthropic_native",
                    "deepseek_native",
                    "public",
                    "disabled",
                    "dashscope",
                    "bigmodel",
                ]
                .contains(&strategy)
                {
                    return Err("Unsupported web search strategy".into());
                }
                Some(strategy.to_string())
            }
            _ => return Err("Web search strategy must be a string or null".into()),
        };
        if p.web_search_strategy != strategy {
            p.supports_web_search = false;
            p.web_search_tested_at = None;
            p.web_search_test_reason = None;
        }
        p.web_search_strategy = strategy;
    }
    for key in ["category", "builtinId"] {
        if let Some(value) = v.get(key) {
            p.settings.insert(key.into(), value.clone());
        }
    }
    if p.provider_type == "harness"
        && p.settings
            .get("builtinId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .is_none()
    {
        return Err("Built-in provider is required".into());
    }
    if p.provider_type == "harness" {
        let catalog: Value =
            serde_json::from_str(include_str!("../../../../../src/data/providerCatalog.json"))
                .map_err(|e| e.to_string())?;
        if !catalog["providers"].as_array().is_some_and(|providers| {
            providers
                .iter()
                .any(|entry| entry["id"] == p.settings["builtinId"])
        }) {
            return Err("Unknown built-in provider".into());
        }
        p.settings.insert("category".into(), json!("builtin"));
    } else {
        p.settings.insert("category".into(), json!("custom"));
        p.settings.remove("builtinId");
    }
    if !p.base_url.is_empty() {
        let url = reqwest::Url::parse(&p.base_url).map_err(|_| "Invalid API URL")?;
        if !["http", "https"].contains(&url.scheme()) {
            return Err("API URL must use http or https".into());
        }
    } else if p.provider_type != "harness" {
        return Err("API URL is required".into());
    }
    let chosen = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let mut own_protocol = std::collections::HashSet::new();
    if let Some(models) = v.get("models") {
        p.models = parse_models(models, &p.models)?;
        own_protocol.extend(
            models
                .as_array()
                .into_iter()
                .flatten()
                .filter(|model| chosen(model, "api").is_some())
                .filter_map(|model| chosen(model, "id")),
        );
    }
    let builtin = p.provider_type == "harness";
    if let Some(protocol) = chosen(&v, "protocol")
        .or_else(|| chosen(&v, "api"))
        .filter(|_| !builtin)
    {
        if !PROTOCOLS.contains(&protocol.as_str()) {
            return Err("Unsupported protocol".into());
        }
        // The provider's protocol is for the models that name none themselves.
        for model in &mut p.models {
            if !own_protocol.contains(&model.id) {
                model.api = Some(protocol.clone());
            }
        }
        let mut used: Vec<&str> = p.models.iter().filter_map(|m| m.api.as_deref()).collect();
        if used.is_empty() {
            used.push(&protocol);
        }
        used.sort_unstable();
        used.dedup();
        if used.len() > 1 {
            p.provider_type = "openai".into();
        }
        match custom_transport(&p.base_url, &used) {
            Some(entry) => p.settings.insert("builtinId".into(), json!(entry)),
            None => p.settings.remove("builtinId"),
        };
    }
    if p.models.iter().any(|m| {
        own_protocol.contains(&m.id)
            && m.api.as_deref().is_some_and(|api| {
                !PROTOCOLS.contains(&api) && !(builtin && api == "bedrock-converse-stream")
            })
    }) {
        return Err("Unsupported protocol".into());
    }
    if builtin && !own_protocol.is_empty() {
        // The editor shows and sends every model's protocol, so these are choices.
        p.settings.insert("protocolChosen".into(), json!(true));
    }
    Ok(p)
}
async fn providers_list(State(state): State<AppState>) -> ApiResult {
    let mut guard = state.config_manager.lock().await;
    let cm = guard
        .as_mut()
        .ok_or_else(|| io_error("Config unavailable"))?;
    provider_list(cm)
}

fn provider_list(cm: &mut crate::config::ConfigManager) -> ApiResult {
    let catalog = cm.model_catalog().map_err(io_error)?;
    let selected = catalog.model.as_deref();
    let default_provider = cm
        .get_default_provider()
        .map(|provider| provider.id.as_str());
    let providers = catalog
        .providers
        .iter()
        .map(|provider| {
            // Only expose saved values to the editor. Never serialize process keys.
            let mut value = if let Some(saved) = cm.get_provider(&provider.id) {
                provider_json(saved)
            } else {
                let mut visible = provider.clone();
                visible.api_key = None;
                visible.base_url.clear();
                provider_json(&visible)
            };
            let selected_model = selected
                .and_then(|key| key.split_once("::"))
                .filter(|(id, _)| *id == provider.id)
                .map(|(_, model)| model);
            value["defaultModel"] = json!(selected_model.or_else(|| {
                (selected.is_none() && default_provider == Some(provider.id.as_str()))
                    .then(|| {
                        provider
                            .models
                            .iter()
                            .find(|model| model.enabled)
                            .map(|model| model.id.as_str())
                    })
                    .flatten()
            }));
            value
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"providers":providers})))
}
async fn providers_create(State(state): State<AppState>, Json(value): Json<Value>) -> ApiResult {
    let provider = parse_provider(value, None).map_err(bad)?;
    let mut guard = state.config_manager.lock().await;
    let cm = guard
        .as_mut()
        .ok_or_else(|| io_error("Config unavailable"))?;
    if cm.get_provider(&provider.id).is_some() {
        return Err(fail(StatusCode::CONFLICT, "Provider ID already exists"));
    }
    cm.add_provider(provider.clone()).map_err(io_error)?;
    Ok(Json(provider_json(&provider)))
}
async fn providers_patch(
    Path(id): Path<String>,
    State(state): State<AppState>,
    Json(value): Json<Value>,
) -> ApiResult {
    let mut guard = state.config_manager.lock().await;
    let cm = guard
        .as_mut()
        .ok_or_else(|| io_error("Config unavailable"))?;
    let previous = cm
        .get_provider(&id)
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Provider not found"))?;
    let provider = parse_provider(value, Some(previous)).map_err(bad)?;
    if provider.id != id && cm.get_provider(&provider.id).is_some() {
        return Err(fail(StatusCode::CONFLICT, "Provider ID already exists"));
    }
    cm.update_config(|c| {
        if c.default_provider_id.as_deref() == Some(&id) {
            c.default_provider_id = Some(provider.id.clone());
        }
        if let Some((_, model)) = c
            .model
            .as_deref()
            .and_then(|v| v.split_once("::"))
            .filter(|(p, _)| *p == id)
        {
            c.model = provider
                .enabled
                .then_some(())
                .and_then(|_| provider.models.iter().find(|m| m.enabled && m.id == model))
                .map(|m| format!("{}::{}", provider.id, m.id));
        }
        if let Some(p) = c.providers.iter_mut().find(|p| p.id == id) {
            *p = provider.clone();
        }
    })
    .map_err(io_error)?;
    Ok(Json(provider_json(&provider)))
}
async fn providers_delete(Path(id): Path<String>, State(state): State<AppState>) -> ApiResult {
    let mut guard = state.config_manager.lock().await;
    let cm = guard
        .as_mut()
        .ok_or_else(|| io_error("Config unavailable"))?;
    cm.remove_provider(&id).map_err(io_error)?;
    Ok(Json(json!({"ok":true})))
}
async fn providers_models_list(State(state): State<AppState>) -> ApiResult {
    let mut guard = state.config_manager.lock().await;
    let cm = guard
        .as_mut()
        .ok_or_else(|| io_error("Config unavailable"))?;
    let models: Vec<Value> = cm
        .model_catalog()
        .map_err(io_error)?
        .providers
        .iter()
        .filter(|p| p.enabled)
        .flat_map(|p| {
            p.models.iter().filter(|m| m.enabled).map(|m| {
                let mut v = model_json(m);
                v["providerId"] = json!(p.id);
                v["providerName"] = json!(p.name);
                v
            })
        })
        .collect();
    Ok(Json(json!({"models":models})))
}
fn discovered_model(model: crate::native_engine::model_listing::ListedModel) -> Value {
    let mut result = json!({
        "id": model.id,
        "name": model.name.as_deref().unwrap_or(&model.id),
        "enabled": true,
    });
    if let Some(context) = model.context_window {
        result["contextWindow"] = json!(context);
    }
    if let Some(output) = model.max_tokens {
        result["maxTokens"] = json!(output.min(model.context_window.unwrap_or(output)));
    }
    if let Some(enabled) = model.reasoning {
        result["reasoning"] = json!(enabled);
    }
    if let Some(levels) = model.thinking_level_map {
        result["thinkingLevelMap"] = json!(levels);
    }
    if let Some(input) = model.input {
        result["inputTypes"] = json!(input);
    }
    result
}

async fn discover_models(provider: &ProviderConfig) -> ApiResult {
    use crate::native_engine::model_listing::{self, ConnectionRejected};
    let models = model_listing::list_models_detailed(
        &provider.provider_type,
        &provider.base_url,
        provider.api_key.as_deref().unwrap_or_default(),
    )
    .await
    // Never forward an upstream body or endpoint credentials over the bridge.
    .map_err(|error| match model_listing::connection_rejected(&error) {
        Some(ConnectionRejected::Unreachable(_)) => io_error("Could not reach model endpoint"),
        Some(ConnectionRejected::Credential(_)) => bad("Model discovery rejected the request"),
        None => bad("Invalid models response"),
    })?;
    let models = models.into_iter().map(discovered_model).collect::<Vec<_>>();
    Ok(Json(json!({"models":models})))
}

async fn fetch_models(Path(id): Path<String>, State(state): State<AppState>) -> ApiResult {
    let provider = {
        let guard = state.config_manager.lock().await;
        guard
            .as_ref()
            .and_then(|cm| cm.get_provider(&id))
            .cloned()
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, "Provider not found"))?
    };
    discover_models(&provider).await
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/providers", get(providers_list).post(providers_create))
        .route(
            "/api/providers/{id}",
            patch(providers_patch).delete(providers_delete),
        )
        .route("/api/providers/models", get(providers_models_list))
        .route("/api/providers/third-party", third_party::route())
        .route("/api/providers/{id}/fetch-models", post(fetch_models))
}

#[cfg(test)]
mod provider_configuration_tests {
    use super::*;

    #[test]
    fn owner_dc_overrides_are_private_and_never_enter_confined_accounts() {
        use crate::runtime::{with_scope_sync, AccountScope};
        // Set provider variables only in this test's subprocess, not in other tests.
        if std::env::var_os("DC_TEST_OWNER_SCOPE").is_none() {
            let module = module_path!().split_once("::").unwrap().1;
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(format!(
                    "{module}::owner_dc_overrides_are_private_and_never_enter_confined_accounts"
                ))
                .env("DC_TEST_OWNER_SCOPE", "1")
                .env("DC_PROVIDER", "p")
                .env("DC_MODEL", "second")
                .env("DC_BASE_URL", "https://temporary.invalid/v1")
                .env("DC_API_KEY", "test-only-transient")
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{output:?}"
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut manager = crate::config::ConfigManager::new(dir.path().into());
        let provider = parse_provider(
            json!({"id":"p", "name":"P", "baseUrl":"https://saved.invalid/v1",
            "models":[{"id":"first"},{"id":"second"}]}),
            None,
        )
        .unwrap();
        manager
            .update_config(|c| {
                c.providers.push(provider);
                c.model = Some("p::first".into());
            })
            .unwrap();
        for confined in [false, true] {
            let scope = AccountScope {
                data_dir: dir.path().into(),
                confined,
            };
            let (view, live) = with_scope_sync(scope, || {
                (
                    provider_list(&mut manager).unwrap().0,
                    manager.runtime_providers().unwrap(),
                )
            });
            assert_eq!(
                view["providers"][0]["defaultModel"],
                if confined { "first" } else { "second" }
            );
            assert!(!view.to_string().contains("test-only-transient"));
            assert!(!view.to_string().contains("temporary.invalid"));
            assert_eq!(live[0].api_key == "test-only-transient", !confined);
            assert_eq!(live[0].base_url.contains("temporary.invalid"), !confined);
        }
        let saved = std::fs::read_to_string(dir.path().join("config/config.json")).unwrap();
        assert!(!saved.contains("test-only-transient") && !saved.contains("temporary.invalid"));
    }

    async fn discover(body: Value) -> ApiResult {
        let app = Router::new().route("/api/v1/models", get(move || async move { Json(body) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result = discover_models(&ProviderConfig {
            base_url: format!("http://{address}/api/v1"),
            provider_type: "openai".into(),
            ..Default::default()
        })
        .await;
        server.abort();
        result
    }

    #[tokio::test]
    async fn reasoning_levels_survive_discovery_patch_and_explicit_reset() {
        let Json(response) = discover(json!({"data":[{
            "id":"m", "capabilities":{"reasoning":{"supported":true, "effort":["none", "high"]}}
        }]}))
        .await
        .unwrap();
        let discovered = &response["models"][0];
        let saved = parse_models(&json!([discovered]), &[]).unwrap();
        let patched = parse_models(&json!([{"id":"m", "name":"renamed"}]), &saved).unwrap();
        let value = model_json(&patched[0]);
        assert_eq!(value["reasoning"], true);
        assert_eq!(
            value["thinkingLevelMap"],
            json!({"off":"none", "high":"high"})
        );
        let cleared = parse_models(
            &json!([{"id":"m", "reasoning":false, "thinkingLevelMap":null}]),
            &patched,
        )
        .unwrap();
        let value = model_json(&cleared[0]);
        assert_eq!(value["reasoning"], false);
        assert!(value.get("thinkingLevelMap").is_none());
        assert!(parse_models(&json!([{"id":"m", "thinkingLevelMap":{"high":1}}]), &[]).is_err());
    }
    #[test]
    fn each_model_keeps_its_own_protocol_and_the_transport_follows() {
        let parse = |models: Value, protocol: &str| {
            parse_provider(
                json!({"id":"gw","name":"GW","format":"openai","baseUrl":"https://gateway.example/v1",
                    "protocol":protocol,"models":models}),
                None,
            )
        };
        let mixed = parse(
            json!([{"id":"a","api":"openai-responses"},{"id":"b","api":"anthropic-messages"},{"id":"c"}]),
            "openai-completions",
        )
        .unwrap();
        let apis: Vec<_> = mixed
            .models
            .iter()
            .map(|m| m.api.as_deref().unwrap())
            .collect();
        assert_eq!(
            apis,
            [
                "openai-responses",
                "anthropic-messages",
                "openai-completions"
            ]
        );
        assert_eq!(mixed.settings["builtinId"], "openai");

        let chat = parse(
            json!([{"id":"a","api":"openai-completions"}]),
            "openai-completions",
        )
        .unwrap();
        assert!(!chat.settings.contains_key("builtinId"));
        // Without per-model choices the provider's protocol applies to all of them.
        let all = parse_provider(json!({"protocol":"openai-responses"}), Some(&chat)).unwrap();
        assert_eq!(all.models[0].api.as_deref(), Some("openai-responses"));
        assert!(parse(json!([{"id":"a","api":"unknown"}]), "openai-completions").is_err());
        assert!(parse(json!([{"id":"a"}]), "bedrock-converse-stream").is_err());
    }

    #[test]
    fn a_built_in_provider_shows_the_protocol_in_use_and_keeps_a_chosen_one() {
        // Saved from an older catalog, before a protocol could be chosen.
        let old: ProviderConfig = serde_json::from_value(json!({"id":"deepseek","name":"DeepSeek",
            "provider_type":"harness","api_key":null,"base_url":"https://api.deepseek.com","enabled":true,
            "is_default":true,"settings":{"category":"builtin","builtinId":"deepseek"},
            "supports_web_search":false,"models":[{"id":"deepseek-flash","name":"Flash","enabled":true,
                "supports_tools":true,"supports_streaming":true,"api":"openai-completions"}]}))
        .unwrap();
        let shown = provider_json(&old);
        assert_eq!(shown["protocol"], "openai-responses");
        assert_eq!(shown["models"][0]["api"], "openai-responses");

        let mut edited = shown;
        edited["models"][0]["api"] = json!("openai-completions");
        let saved = parse_provider(edited, Some(&old)).unwrap();
        assert_eq!(
            provider_json(&saved)["models"][0]["api"],
            "openai-completions"
        );
        assert_eq!(
            crate::runtime::provider_from_config(&saved).models[0]
                .api
                .as_deref(),
            Some("openai-completions")
        );
    }

    #[tokio::test]
    async fn provider_discovery_keeps_metadata_and_missing_fields_distinct() {
        let Json(response) = discover(json!({"data":[
            {"id":"gpt-4o"},
            {"id":"gateway-model","display_name":"Gateway Model","context_length":256000,
             "architecture":{"input_modalities":["text","image"],"output_modalities":["text"]},
             "top_provider":{"max_completion_tokens":32000}}
        ]}))
        .await
        .unwrap();
        let bare = &response["models"][1];
        assert_eq!(bare["id"], "gpt-4o");
        assert!(bare.get("inputTypes").is_none());
        assert!(bare.get("contextWindow").is_none());
        let metadata = &response["models"][0];
        assert_eq!(metadata["name"], "Gateway Model");
        assert_eq!(metadata["contextWindow"], 256000);
        assert_eq!(metadata["maxTokens"], 32000);
        assert_eq!(metadata["inputTypes"], json!(["text", "image"]));
        assert!(discover(json!({"data":[{"name":"missing id"}]}))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn provider_discovery_parses_limits_and_only_input_modalities() {
        let Json(response) = discover(json!({"data":[
            {"id":"image-generator","context_window":"1.5M","max_output_tokens":"32K",
             "architecture":{"modality":"text->image"}},
            {"id":"vision-name","supports_vision":false,"limits":{"context":1000,"output":2000}}
        ]}))
        .await
        .unwrap();
        let model = &response["models"][0];
        assert_eq!(model["contextWindow"], 1500000);
        assert_eq!(model["maxTokens"], 32000);
        assert_eq!(model["inputTypes"], json!(["text"]));
        let text_only = &response["models"][1];
        assert_eq!(text_only["inputTypes"], json!(["text"]));
        assert_eq!(text_only["maxTokens"], 1000);
    }

    #[tokio::test]
    async fn provider_discovery_accepts_codex_slugs_and_rejects_partial_lists() {
        let Json(response) = discover(json!({"models":[{
            "slug":"glm-5.4", "display_name":"GLM 5.4", "input_modalities":["text"],
            "supported_reasoning_levels":[{"effort":"high"}]
        }]}))
        .await
        .unwrap();
        assert_eq!(response["models"][0]["id"], "glm-5.4");
        assert_eq!(response["models"][0]["thinkingLevelMap"]["high"], "high");
        let (status, Json(error)) = discover(json!({"models":[{"slug":"ok"},{"slug":"bad id"}]}))
            .await
            .unwrap_err();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error["error"], "Invalid models response");
    }

    #[test]
    fn web_search_strategy_is_validated_and_preserved() {
        let mut provider = parse_provider(json!({"id":"search","name":"Search","baseUrl":"https://gateway.example/v1","webSearchStrategy":"deepseek_native"}), None).unwrap();
        provider.supports_web_search = true;
        provider.web_search_tested_at = Some(123);
        provider.web_search_test_reason = Some("previous probe".into());
        let unchanged = parse_provider(json!({"name":"Renamed"}), Some(&provider)).unwrap();
        assert_eq!(
            unchanged.web_search_strategy.as_deref(),
            Some("deepseek_native")
        );
        assert_eq!(unchanged.web_search_tested_at, Some(123));
        for strategy in [
            "auto",
            "openai_native",
            "anthropic_native",
            "deepseek_native",
            "public",
            "disabled",
            "dashscope",
            "bigmodel",
        ] {
            let parsed =
                parse_provider(json!({"webSearchStrategy":strategy}), Some(&provider)).unwrap();
            assert_eq!(provider_json(&parsed)["webSearchStrategy"], strategy);
        }
        let changed =
            parse_provider(json!({"webSearchStrategy":"openai"}), Some(&provider)).unwrap();
        assert_eq!(
            changed.web_search_strategy.as_deref(),
            Some("openai_native")
        );
        assert!(!changed.supports_web_search);
        assert!(changed.web_search_tested_at.is_none());
        assert!(changed.web_search_test_reason.is_none());
        assert!(
            parse_provider(json!({"webSearchStrategy":null}), Some(&provider))
                .unwrap()
                .web_search_strategy
                .is_none()
        );
        for invalid in [json!("unknown"), json!(true), json!(7), json!({})] {
            assert!(parse_provider(json!({"webSearchStrategy":invalid}), Some(&provider)).is_err());
        }
    }
    #[test]
    fn provider_configuration_roundtrip_and_validation() {
        let input = json!({"id":"test-local","name":"Test","baseUrl":"http://127.0.0.1:8317/v1","apiKey":"test-key","format":"openai","models":[{"id":"same-model","name":"Model","contextWindow":1000000,"maxTokens":32000,"inputTypes":["text","image"]}]});
        let mut provider = parse_provider(input.clone(), None).unwrap();
        provider = parse_provider(
            json!({"webSearchStrategy":"deepseek_native"}),
            Some(&provider),
        )
        .unwrap();
        assert_eq!(provider.models[0].context_window, Some(1000000));
        assert_eq!(
            provider.models[0].catalog_input.as_ref().unwrap(),
            &["text", "image"]
        );
        let patch = parse_provider(
            json!({"models":[{"id":"same-model","name":"Renamed"}]}),
            Some(&provider),
        )
        .unwrap();
        assert_eq!(patch.models[0].max_tokens, Some(32000));
        assert_eq!(
            patch.models[0].catalog_input,
            provider.models[0].catalog_input
        );
        for invalid in [
            json!({"inputTypes":[]}),
            json!({"inputTypes":"text"}),
            json!({"maxTokens":0}),
            json!({"contextWindow":100,"maxTokens":101}),
        ] {
            let mut value = input.clone();
            value["models"][0]
                .as_object_mut()
                .unwrap()
                .extend(invalid.as_object().unwrap().clone());
            assert!(parse_provider(value, None).is_err());
        }
        assert!(parse_provider(json!({"id":"changed"}), Some(&provider)).is_err());
        let dir = std::env::temp_dir().join(format!("provider-test-{}", uuid::Uuid::new_v4()));
        let mut config = crate::config::ConfigManager::new(dir.clone());
        config.add_provider(provider.clone()).unwrap();
        config
            .update_config(|c| c.providers[0].name = "Updated".into())
            .unwrap();
        let reloaded = crate::config::ConfigManager::new(dir.clone());
        assert_eq!(reloaded.get_provider("test-local").unwrap().name, "Updated");
        assert_eq!(
            reloaded
                .get_provider("test-local")
                .unwrap()
                .web_search_strategy
                .as_deref(),
            Some("deepseek_native")
        );
        assert_eq!(
            reloaded.get_provider("test-local").unwrap().models[0].context_window,
            Some(1000000)
        );
        std::fs::remove_dir_all(dir).unwrap();
        let path = std::env::temp_dir().join(format!("provider-fail-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, "occupied").unwrap();
        let mut config = crate::config::ConfigManager::new(path.clone());
        assert!(config.add_provider(provider).is_err());
        assert!(config.get_config().providers.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn image_mode_accepts_only_the_two_policies() {
        for mode in ["preserve", "ocr_text"] {
            let provider = parse_provider(
                json!({"id":"p","name":"P","baseUrl":"https://example.com/v1","models":[{"id":"m","imageMode":mode}]}),
                None,
            )
            .unwrap();
            assert_eq!(provider.models[0].image_mode.as_deref(), Some(mode));
        }
        let null = parse_provider(
            json!({"id":"p","name":"P","baseUrl":"https://example.com/v1","models":[{"id":"m","imageMode":null}]}),
            None,
        )
        .unwrap();
        assert!(null.models[0].image_mode.is_none());
        for invalid in [
            json!("ocr_magic"),
            json!("PRESERVE"),
            json!(123),
            json!(true),
        ] {
            let value = json!({"id":"p","name":"P","baseUrl":"https://example.com/v1","models":[{"id":"m","imageMode":invalid}]});
            assert!(parse_provider(value, None).is_err());
        }
    }
}
