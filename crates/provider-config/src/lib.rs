//! Selection policy shared by standalone clients and the desktop/server bridge.
mod schema;
pub use schema::*;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::path::Path;

#[derive(Default, Deserialize)]
pub struct Catalog {
    pub providers: Vec<ProviderConfig>,
    pub default_provider_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl Catalog {
    pub fn read(root: &Path) -> Result<Self> {
        ensure!(root.is_absolute(), "Data directory must be absolute");
        let path = root.join("config/config.json");
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("Invalid config: {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }
}

// Do not derive Debug or Serialize: these values are request-only.
#[derive(Default)]
pub struct Overrides {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub key: Option<String>,
}

pub fn split_model(model: &str) -> (Option<&str>, &str) {
    model
        .split_once("::")
        .map_or((None, model), |(p, m)| (Some(p), m))
}

/// Only the documented context selector is special. Literal model IDs win first.
pub fn one_million_context_base(id: &str) -> Option<&str> {
    let end = id.len().checked_sub(4)?;
    if !id.get(end..)?.eq_ignore_ascii_case("[1m]") {
        return None;
    }
    let base = id[..end].trim_end();
    (!base.is_empty()).then_some(base)
}

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.trim().is_empty())
}

impl Overrides {
    pub fn from_env() -> Self {
        Self {
            provider: variable("DC_PROVIDER"),
            model: variable("DC_MODEL"),
            base_url: variable("DC_BASE_URL").or_else(|| variable("DC_URL")),
            key: variable("DC_API_KEY"),
        }
    }

    /// Explicit selections and resumed sessions win. A provider-qualified model
    /// may override a lower-priority default, never a conflicting explicit ID.
    pub fn select(
        mut self,
        provider: Option<&str>,
        model: Option<&str>,
        saved: Option<&str>,
        default_provider: Option<&str>,
    ) -> Result<Self> {
        let qualified = model.and_then(|m| split_model(m).0);
        let env_qualified = self.model.as_deref().and_then(|m| split_model(m).0);
        let explicit = provider.or(qualified);
        if let (Some(id), Some(env_id)) = (explicit, self.provider.as_deref().or(env_qualified)) {
            if id != env_id {
                self = Self::default();
            }
        }
        let pinned = explicit.or(self.provider.as_deref());
        let chosen = model
            .or(self.model.as_deref())
            .or_else(|| saved.filter(|s| pinned.is_none_or(|p| split_model(s).0 == Some(p))));
        let (prefix, raw) = chosen.map(split_model).unwrap_or((None, ""));
        if let (Some(id), Some(p)) = (pinned, prefix) {
            ensure!(id == p, "Provider conflicts with qualified model ID");
        }
        ensure!(
            chosen.is_none() || (!raw.trim().is_empty() && !raw.contains("::")),
            "Invalid model ID"
        );
        let selected = pinned.or(prefix).or_else(|| {
            if self.base_url.is_some() && chosen.is_some() {
                None
            } else {
                default_provider
            }
        });
        ensure!(
            selected.is_none_or(|p| !p.trim().is_empty()),
            "Invalid provider ID"
        );
        Ok(Self {
            provider: selected.map(String::from),
            model: chosen.map(|_| raw.to_owned()),
            base_url: self.base_url,
            key: self.key,
        })
    }

    /// Bind overrides only to the selected provider in a transient catalog.
    /// Return the provider and model indexes, never a key in a UI preference.
    pub fn bind(&self, providers: &mut Vec<ProviderConfig>) -> Result<(usize, usize)> {
        let id = self.provider.as_deref();
        let wanted = self.model.as_deref().map(|raw| {
            if providers.iter().any(|p| {
                p.enabled
                    && id.is_none_or(|id| id == p.id)
                    && p.models.iter().any(|m| m.enabled && m.id == raw)
            }) {
                raw
            } else {
                one_million_context_base(raw).unwrap_or(raw)
            }
        });
        let mut found = None;
        for (i, p) in providers.iter().enumerate() {
            if !p.enabled || id.is_some_and(|id| id != p.id) {
                continue;
            }
            if let Some(j) = p
                .models
                .iter()
                .position(|m| m.enabled && wanted.is_none_or(|id| id == m.id))
            {
                ensure!(
                    found.is_none(),
                    "Ambiguous model; select --provider or provider::model"
                );
                found = Some((i, j));
                if wanted.is_none() {
                    break;
                }
            }
        }
        if found.is_none() && id.is_none() && self.base_url.is_some() {
            let model = wanted.context("Set DC_MODEL or select --model")?;
            ensure!(
                !providers
                    .iter()
                    .any(|p| p.models.iter().any(|m| m.id == model) || p.id == "dc-env"),
                "Model is disabled or unavailable"
            );
            found = Some((providers.len(), 0));
            providers.push(ProviderConfig {
                id: "dc-env".into(),
                name: "DC environment".into(),
                enabled: true,
                provider_type: "openai".into(),
                models: vec![ModelConfig {
                    id: model.into(),
                    name: model.into(),
                    enabled: true,
                    supports_tools: true,
                    supports_streaming: true,
                    ..Default::default()
                }],
                ..Default::default()
            });
        }
        let (i, j) = found.context("No matching enabled provider/model in config/config.json; set DC_BASE_URL and DC_MODEL or select a configured model")?;
        let p = &mut providers[i];
        if let Some(url) = &self.base_url {
            p.base_url.clone_from(url);
            p.settings.remove("builtinId");
            p.settings.remove("apiKeyEnv");
            p.api_key = self.key.clone();
        } else if let Some(key) = &self.key {
            p.api_key = Some(key.clone());
        } else if let Some(name) = p.settings.get("apiKeyEnv").and_then(|v| v.as_str()) {
            p.api_key = Some(
                variable(name).context("Configured key environment variable is empty or unset")?,
            );
        } else if let Some(builtin) = p.settings.get("builtinId").and_then(|v| v.as_str()) {
            if let Some(key) = variable(&credential_env(builtin)) {
                p.api_key = Some(key);
            }
        }
        Ok((i, j))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_and_provider_isolation() {
        let env = || Overrides {
            provider: Some("b".into()),
            model: Some("two".into()),
            base_url: Some("https://example.test/v1".into()),
            key: Some("fixture".into()),
        };
        let saved = Some("a::one");
        let req = env().select(None, None, saved, Some("c")).unwrap();
        assert_eq!(req.provider.as_deref(), Some("b"));
        assert_eq!(req.model.as_deref(), Some("two"));
        let req = env().select(Some("a"), None, saved, None).unwrap();
        assert_eq!(req.model.as_deref(), Some("one"));
        assert!(req.key.is_none() && req.base_url.is_none());
        assert!(env()
            .select(Some("a"), Some("b::two"), saved, None)
            .is_err());
        let req = Overrides::default()
            .select(None, None, saved, Some("b"))
            .unwrap();
        assert_eq!(req.provider.as_deref(), Some("a"));
    }

    #[test]
    fn saved_effort_respects_disabled_reasoning_and_wire_aliases() {
        let mut model = ModelConfig::default();
        assert_eq!(model.wire_effort(Some("off")).as_deref(), Some("none"));
        model.thinking_level_map = Some(
            [
                ("low".into(), Some("small".into())),
                ("medium".into(), None),
                ("high".into(), Some("large".into())),
            ]
            .into(),
        );
        assert_eq!(model.wire_effort(Some("medium")).as_deref(), Some("small"));
        assert_eq!(model.wire_effort(Some("xhigh")).as_deref(), Some("large"));
        model.reasoning = Some(false);
        assert_eq!(model.wire_effort(Some("high")), None);
    }

    #[test]
    fn qualified_context_selection_keeps_literal_names_first() {
        let model = |id: &str| ModelConfig {
            id: id.into(),
            enabled: true,
            ..Default::default()
        };
        let mut providers = vec![ProviderConfig {
            id: "p".into(),
            enabled: true,
            models: vec![model("m"), model("m[1m]")],
            ..Default::default()
        }];
        let selection = Overrides::default()
            .select(None, None, Some("p::m[1m]"), None)
            .unwrap();
        assert_eq!(selection.bind(&mut providers).unwrap(), (0, 1));
        providers[0].models.pop();
        assert_eq!(selection.bind(&mut providers).unwrap(), (0, 0));
    }

    #[test]
    fn changed_endpoint_does_not_inherit_key_or_builtin() {
        let mut providers = vec![ProviderConfig {
            id: "p".into(),
            enabled: true,
            api_key: Some("saved".into()),
            settings: [
                ("builtinId".into(), "openai".into()),
                ("apiKeyEnv".into(), "UNSET_FIXTURE".into()),
            ]
            .into(),
            models: vec![ModelConfig {
                enabled: true,
                id: "one".into(),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let req = Overrides {
            base_url: Some("https://example.test".into()),
            ..Default::default()
        };
        req.bind(&mut providers).unwrap();
        assert!(providers[0].api_key.is_none() && providers[0].settings.is_empty());
        providers[0].models[0].enabled = false;
        assert!(req.bind(&mut providers).is_err());
    }
}
