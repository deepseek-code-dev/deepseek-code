//! Resolve a user's logical level before rendering it or encoding a request.
//! Wire aliases belong to the selected endpoint, never to session preferences.
use super::provider_manager::{ModelConfig, Provider, ResolvedProvider};
use std::borrow::Cow;

pub use deepseek_code_provider_config::EFFORT_LEVELS as LEVELS;

#[derive(Debug, Clone)]
pub struct EffortPolicy {
    wire: [Option<Cow<'static, str>>; LEVELS.len()],
}

impl EffortPolicy {
    pub fn new(provider: &Provider, model: &ModelConfig) -> Self {
        let disabled = Self {
            wire: LEVELS.map(|_| None),
        };
        if model.reasoning == Some(false) {
            return disabled;
        }
        // An explicit map is a whitelist, including when intentionally empty.
        if let Some(map) = &model.thinking_level_map {
            return Self {
                wire: LEVELS.map(|level| {
                    deepseek_code_provider_config::declared_effort(map, level).map(Cow::Owned)
                }),
            };
        }
        // The same ID on a different gateway may have a different set of levels.
        let vendor = provider.builtin_id.as_deref().unwrap_or(&provider.id);
        let entry = super::provider_runtime::catalog_entry(vendor)
            .and_then(|entry| entry["models"].as_array())
            .and_then(|models| {
                let bare = super::opencode_catalog::normalize(&model.id);
                models
                    .iter()
                    .find(|m| m["id"] == model.id)
                    .or_else(|| models.iter().find(|m| m["id"] == bare))
            })
            // A new version is on sale before the catalog lists it. Its family
            // refuses `none`, so guessing the general levels fails every turn.
            .or_else(|| super::provider_runtime::family_model(&model.id));
        if let Some(entry) = entry {
            if model.reasoning.is_none() && entry["reasoning"] == false {
                return disabled;
            }
            if let Some(map) = entry["thinkingLevelMap"].as_object() {
                // Older catalog entries like {"off":null} or {"max":"max"}
                // only patch the base levels. A declared list is authoritative.
                let patch = map.len() < LEVELS.len()
                    && !["low", "medium", "high"]
                        .iter()
                        .any(|key| map.get(*key).is_some_and(|v| v.is_string()));
                return Self {
                    wire: LEVELS.map(|level| match map.get(level) {
                        Some(value) => value
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(Cow::Borrowed),
                        None if patch && matches!(level, "off" | "low" | "medium" | "high") => {
                            Some(Self::identity(level))
                        }
                        None => None,
                    }),
                };
            }
        }
        // No declaration: retain the pre-existing CLI choices.
        Self {
            wire: LEVELS.map(|level| (level != "minimal").then(|| Self::identity(level))),
        }
    }

    fn identity(level: &'static str) -> Cow<'static, str> {
        Cow::Borrowed(if level == "off" { "none" } else { level })
    }

    pub fn enabled(&self) -> bool {
        self.wire.iter().any(Option::is_some)
    }

    fn supported(&self) -> impl Iterator<Item = usize> + '_ {
        (0..LEVELS.len()).filter(|&i| self.wire[i].is_some())
    }

    pub fn levels(&self) -> Vec<&'static str> {
        std::iter::once("default")
            .chain(self.supported().map(|i| LEVELS[i]))
            .collect()
    }

    /// Equal distances choose the lower level, except `off`, which would turn
    /// thinking off unasked; default never opts into reasoning.
    fn nearest(&self, requested: Option<&str>) -> Option<usize> {
        let requested = requested?;
        let index = LEVELS.iter().position(|&level| level == requested)?;
        self.supported()
            .min_by_key(|&i| (i.abs_diff(index), i == 0))
    }

    pub fn resolve(&self, requested: Option<&str>) -> Option<&'static str> {
        self.nearest(requested).map(|i| LEVELS[i])
    }

    pub(super) fn wire(&self, requested: Option<&str>) -> Option<&str> {
        self.wire[self.nearest(requested)?].as_deref()
    }
}

impl ResolvedProvider {
    pub fn effort_policy(&self) -> EffortPolicy {
        EffortPolicy::new(&self.provider, &self.model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_engine::{anthropic_client::AnthropicClient, openai_client::OpenAIClient};
    use serde_json::{json, Value};

    fn model(id: &str) -> ResolvedProvider {
        let provider: Provider = serde_json::from_value(json!({
            "id":"account", "name":"Account", "builtin_id":"opencode-go", "enabled":true,
            "api_format":"openai", "api_key":"fixture", "base_url":"http://localhost/v1",
            "models":[{"id":id,"name":id,"enabled":true,"supports_web_search":false}]
        }))
        .unwrap();
        ResolvedProvider {
            model: provider.models[0].clone(),
            provider,
        }
    }

    fn body(p: &ResolvedProvider) -> Value {
        OpenAIClient::request_body(p, vec![], None, vec![], 8192, None, None)
            .unwrap()
            .body
    }

    #[test]
    fn go_mimo_clamps_before_the_first_request_for_both_protocols() {
        for id in ["mimo-v2.6-pro", "mimo-v2.6-flash"] {
            let mut p = model(id);
            let policy = p.effort_policy();
            assert_eq!(policy.resolve(Some("minimal")), Some("low"));
            assert_eq!(policy.levels(), ["default", "off", "low", "medium", "high"]);
            assert_eq!(policy.resolve(Some("xhigh")), Some("high"));
            assert_eq!(policy.resolve(Some("max")), Some("high"));
            assert!(body(&p).get("reasoning").is_none());
            p.model.effort = Some("xhigh".into());
            assert_eq!(body(&p)["reasoning"]["effort"], "high");
            p.model.api = Some("openai-completions".into());
            assert_eq!(body(&p)["reasoning_effort"], "high");
            p.model.effort = Some("off".into());
            assert_eq!(body(&p)["reasoning_effort"], "none");
        }
    }

    #[test]
    fn declared_levels_win_and_use_the_lower_neighbor_on_a_tie() {
        let mut p = model("deepseek-v4.1-flash");
        let policy = p.effort_policy();
        assert_eq!(policy.levels(), ["default", "low", "high", "max"]);
        assert_eq!(policy.resolve(Some("medium")), Some("low"));
        assert_eq!(policy.resolve(Some("xhigh")), Some("high"));
        p.model.effort = Some("xhigh".into());
        assert_eq!(body(&p)["reasoning"]["effort"], "high");
        p.model.api = Some("openai-completions".into());
        let chat = body(&p);
        assert_eq!(chat["thinking"]["type"], "enabled");
        assert_eq!(chat["reasoning_effort"], "high");
        p.model.thinking_level_map = Some(
            serde_json::from_value(json!({"minimal":"small", "xhigh":"large", "high":null}))
                .unwrap(),
        );
        assert_eq!(p.effort_policy().levels(), ["default", "minimal", "xhigh"]);
        assert_eq!(body(&p)["reasoning_effort"], "large");
        p.model.api = Some("openai-responses".into());
        assert_eq!(body(&p)["reasoning"]["effort"], "large");
        p.provider.builtin_id = None;
        p.model.api = None;
        p.model.effort = Some("low".into());
        assert_eq!(body(&p)["reasoning_effort"], "small");
    }

    #[test]
    fn an_unlisted_version_uses_the_levels_of_its_family() {
        for (vendor, id) in [
            (Some("openai"), "gpt-6.3-astra"),
            (None, "gpt-6.3-astra"),
            (Some("openai-codex"), "openai/gpt-6.9-astra"),
        ] {
            let mut p = model(id);
            p.provider.builtin_id = vendor.map(Into::into);
            p.model.api = Some("openai-responses".into());
            assert!(!p.effort_policy().levels().contains(&"off"), "{id}");
            let sent = |p: &ResolvedProvider| {
                let body = body(p);
                let nested = body["reasoning"]["effort"].clone();
                if nested.is_null() {
                    body["reasoning_effort"].clone()
                } else {
                    nested
                }
            };
            // Off is what Desktop starts with; the endpoint answers it with 400.
            p.model.effort = Some("off".into());
            assert_eq!(sent(&p), "low", "{vendor:?} {id}");
            p.model.effort = Some("xhigh".into());
            assert_eq!(sent(&p), "xhigh", "{vendor:?} {id}");
        }
        // A declared list still wins, and other models keep the general levels.
        let mut p = model("gpt-6.3-astra");
        p.provider.builtin_id = Some("openai".into());
        p.model.thinking_level_map =
            Some(serde_json::from_value(json!({"off":"none", "high":"high"})).unwrap());
        assert_eq!(p.effort_policy().resolve(Some("off")), Some("off"));
        let mut p = model("my-own-model");
        p.provider.builtin_id = Some("openai".into());
        assert_eq!(p.effort_policy().resolve(Some("off")), Some("off"));
    }

    #[test]
    fn disabled_reasoning_omits_effort_even_if_legacy_thinking_is_on() {
        let mut p = model("mimo-v2.6-pro");
        p.model.reasoning = Some(false);
        p.model.effort = Some("high".into());
        assert!(!p.effort_policy().enabled());
        assert_eq!(p.effort_policy().levels(), ["default"]);
        assert!(body(&p).get("reasoning").is_none());
        assert!(body(&p).get("include").is_none());
        p.provider.builtin_id = None;
        assert!(body(&p).get("reasoning_effort").is_none());
        let anthropic =
            AnthropicClient::request_body(&p, vec![], None, vec![], 8192, true, None).unwrap();
        assert!(anthropic.get("thinking").is_none());
        assert!(anthropic.get("output_config").is_none());
    }

    #[test]
    fn catalog_overrides_do_not_restrict_unrelated_endpoints() {
        let mut p = model("mimo-v2.6-pro");
        p.provider.builtin_id = None;
        assert_eq!(p.effort_policy().resolve(Some("xhigh")), Some("xhigh"));
        p.provider.builtin_id = Some("azure-openai-responses".into());
        p.model.id = "gpt-5".into();
        assert_eq!(
            p.effort_policy().levels(),
            ["default", "low", "medium", "high"]
        );
        p.model.thinking_level_map = Some(Default::default());
        assert!(!p.effort_policy().enabled());
    }
}
