//! V3 recovery grants are separate from the exact snapshot digest. A cold
//! observer may lose entries, but it must never acquire a new route or account.
use super::{store::digest, BindingSnapshot, Provider};
use crate::native_engine::provider_manager::ModelConfig;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Shared with CLI capture: a cloud account can depend on more than an API key.
pub fn adapter_variables(builtin: Option<&str>) -> &'static [&'static str] {
    match builtin {
        Some("amazon-bedrock") => &[
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AWS_SHARED_CREDENTIALS_FILE",
            "AWS_PROFILE",
            "AWS_REGION",
            "AWS_DEFAULT_REGION",
            "AWS_BEARER_TOKEN_BEDROCK",
        ],
        Some("google-vertex") => &[
            "GOOGLE_CLOUD_PROJECT",
            "GCLOUD_PROJECT",
            "GOOGLE_CLOUD_LOCATION",
            "GOOGLE_OAUTH_ACCESS_TOKEN",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "GOOGLE_CLOUD_API_KEY",
        ],
        Some("azure-openai-responses") => &[
            "AZURE_OPENAI_BASE_URL",
            "AZURE_OPENAI_RESOURCE_NAME",
            "AZURE_OPENAI_API_VERSION",
        ],
        Some("cloudflare-ai-gateway" | "cloudflare-workers-ai") => {
            &["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_GATEWAY_ID"]
        }
        _ => &[],
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Recovery {
    route: String,
    account: String,
    models: BTreeSet<String>,
    environment: BTreeSet<String>,
}

fn route(state: &BindingSnapshot) -> Result<String> {
    let selected = state.active()?;
    let p = &selected.provider;
    digest(&(
        &state.provider_id,
        &state.model,
        &selected.model.id,
        &selected.model.api,
        &p.base_url,
        &p.api_format,
        &p.builtin_id,
    ))
}

fn account(state: &BindingSnapshot, p: &Provider) -> Result<String> {
    let builtin = p.builtin_id.as_deref();
    let mut names = adapter_variables(builtin).to_vec();
    let key;
    if let Some(id) = builtin.filter(|_| p.api_key.is_empty()) {
        key = crate::native_engine::provider_runtime::credential_env(id);
        names.push(&key);
    }
    for name in ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_GATEWAY_ID"] {
        if p.base_url.contains(&format!("{{{name}}}")) {
            names.push(name);
        }
    }
    let inputs: Vec<_> = names
        .into_iter()
        .map(|name| (name, super::account_var_os(Some(state), name)))
        .collect();
    digest(&(
        &p.id,
        &p.base_url,
        &p.api_format,
        &p.builtin_id,
        &p.api_key,
        inputs,
    ))
}

fn model_grant(account: &str, provider: &Provider, model: &ModelConfig) -> Result<String> {
    digest(&(account, &provider.web_search_strategy, model, &model.effort))
}

impl Recovery {
    pub(super) fn new(state: &BindingSnapshot) -> Result<Self> {
        let mut models = BTreeSet::new();
        for p in state.providers.iter().filter(|p| p.enabled) {
            let identity = account(state, p)?;
            for m in p.models.iter().filter(|m| m.enabled) {
                models.insert(model_grant(&identity, p, m)?);
            }
        }
        let account = account(state, &state.active()?.provider)?;
        let mut environment = BTreeSet::new();
        for (name, value) in &state.environment {
            if let Some(value) = value {
                environment.insert(digest(&(&account, name, value))?);
            }
        }
        Ok(Self {
            route: route(state)?,
            account,
            models,
            environment,
        })
    }

    pub(super) fn mismatch(&self, state: &BindingSnapshot) -> Option<&'static str> {
        let Ok(selected) = state.active() else {
            return Some("The saved provider or model is missing or disabled");
        };
        if route(state).ok().as_ref() != Some(&self.route) {
            return Some("The session endpoint, model or API protocol changed");
        }
        if account(state, &selected.provider).ok().as_ref() != Some(&self.account) {
            return Some("The session credentials or cloud account changed");
        }
        None
    }

    /// Filter before installation, not just at active-model lookup. SDK agents,
    /// auto routing and classifiers can resolve other entries from this snapshot.
    pub(super) fn restrict(&self, state: &mut BindingSnapshot) -> Result<bool> {
        if self.mismatch(state).is_some() {
            return Ok(false);
        }
        let mut providers = Vec::new();
        for p in state.providers.iter().filter(|p| p.enabled) {
            let identity = account(state, p)?;
            let mut models = Vec::new();
            for m in p.models.iter().filter(|m| m.enabled) {
                if self.models.contains(&model_grant(&identity, p, m)?) {
                    models.push(m.clone());
                }
            }
            if !models.is_empty() {
                providers.push(Provider {
                    models,
                    ..p.clone()
                });
            }
        }
        let mut environment = state.environment.clone();
        for (name, value) in &mut environment {
            if let Some(input) = value.as_ref() {
                if !self
                    .environment
                    .contains(&digest(&(&self.account, name, input))?)
                {
                    // Explicit removals also clear inherited variables in child processes.
                    *value = None;
                }
            }
        }
        let projected = BindingSnapshot {
            providers,
            environment,
            generation: state.generation,
            provider_id: state.provider_id.clone(),
            model: state.model.clone(),
            observation_only: state.observation_only,
        };
        if self.mismatch(&projected).is_some() {
            return Ok(false);
        }
        *state = projected;
        Ok(true)
    }
}
