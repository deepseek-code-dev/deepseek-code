//! Model discovery with the runtime's per-request foreground admission policy.
use anyhow::Result;
pub use deepseek_code_provider_client::model_listing::{
    apply_upstream, connection_rejected, display_url, parse_input, parse_reasoning, redact_secrets,
    ConnectionRejected, ListedModel, ModelSync,
};

pub async fn list_models_detailed(
    protocol: &str,
    base_url: &str,
    api_key: &str,
) -> Result<Vec<ListedModel>> {
    deepseek_code_provider_client::model_listing::list_models_with_check(
        protocol,
        base_url,
        api_key,
        crate::foreground::check,
    )
    .await
}

pub async fn list_models(protocol: &str, base_url: &str, api_key: &str) -> Result<Vec<String>> {
    Ok(list_models_detailed(protocol, base_url, api_key)
        .await?
        .into_iter()
        .map(|model| model.id)
        .collect())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn saved_reasoning_levels_roundtrip_through_runtime() {
        let provider: crate::config::ProviderConfig = serde_json::from_value(json!({
            "id":"p", "name":"provider", "provider_type":"openai", "base_url":"",
            "models":[{"id":"m", "name":"model", "enabled":true,
                "supports_tools":true, "supports_streaming":true,
                "thinkingLevelMap":{"high":"strong", "xhigh":null}}],
            "enabled":true, "is_default":false, "settings":{}, "supports_web_search":false
        }))
        .unwrap();
        let runtime = crate::runtime::provider_from_config(&provider);
        let wire = serde_json::to_value(&runtime.models[0]).unwrap();
        let restored: super::super::provider_manager::ModelConfig =
            serde_json::from_value(wire).unwrap();
        assert_eq!(
            restored.thinking_level_map,
            provider.models[0].thinking_level_map
        );
    }
}
