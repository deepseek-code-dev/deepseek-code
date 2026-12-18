//! Checkpoint settings: `orchestration.checkpoint` in `settings.json`.
use crate::services::shell_settings::{document, save_document};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const SETTINGS_KEY: &str = "orchestration";
/// Levels a role can ask for. `None` keeps the model's default.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
/// The Operator's compaction reminder when the Supervisor is a gpt-* model:
/// those are configured with a 256k window.
pub const GPT_OPERATOR_REMINDER_TOKENS: u64 = 200_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RoleModel {
    /// `provider::model`. `None` uses the session's model.
    pub model: Option<String>,
    pub effort: Option<String>,
}

impl RoleModel {
    pub fn selector(&self) -> Option<(&str, &str)> {
        self.model.as_deref()?.split_once("::")
    }

    fn validate(&self, role: &str) -> Result<()> {
        if let Some(model) = &self.model {
            ensure!(
                model.len() <= 400
                    && !model.chars().any(char::is_control)
                    && model
                        .split_once("::")
                        .is_some_and(|(p, m)| !p.trim().is_empty() && !m.trim().is_empty()),
                "The Checkpoint {role} model must be PROVIDER::MODEL"
            );
        }
        if let Some(effort) = &self.effort {
            ensure!(
                EFFORTS.contains(&effort.as_str()),
                "The Checkpoint {role} effort must be one of {}",
                EFFORTS.join(", ")
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CheckpointConfig {
    pub supervisor: RoleModel,
    pub operator: RoleModel,
    /// Operator model calls between two checks.
    pub calls_per_check: u32,
    /// Operator model calls one task may use before it pauses for the user.
    /// `None` sets no limit.
    pub max_calls: Option<u32>,
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        Self {
            supervisor: RoleModel::default(),
            operator: RoleModel::default(),
            calls_per_check: 10,
            max_calls: None,
        }
    }
}

impl CheckpointConfig {
    pub fn validate(&self) -> Result<()> {
        self.supervisor.validate("Supervisor")?;
        self.operator.validate("Operator")?;
        ensure!(
            (1..=100).contains(&self.calls_per_check),
            "Check every 1 to 100 model calls"
        );
        ensure!(
            self.max_calls.is_none_or(|max| (1..=100_000).contains(&max)),
            "The task budget must be 1 to 100000 model calls, or null for no limit"
        );
        Ok(())
    }

    /// What the Operator runs on. `session` is the session's own model when
    /// the Supervisor's took its place; without it the two are the same.
    pub fn operator_model(&self, session: Option<RoleModel>) -> RoleModel {
        let mut operator = self.operator.clone();
        if let (None, Some(session)) = (&operator.model, session) {
            operator.model = session.model;
            operator.effort = operator.effort.or(session.effort);
        }
        operator
    }

    pub fn load(data_dir: &Path) -> Result<Self> {
        let value = document(data_dir)?[SETTINGS_KEY]["checkpoint"].take();
        if value.is_null() {
            return Ok(Self::default());
        }
        let config: Self = serde_json::from_value(value)
            .context("Invalid orchestration.checkpoint in settings.json")?;
        config.validate()?;
        Ok(config)
    }

    pub fn save(&self, data_dir: &Path) -> Result<()> {
        self.validate()?;
        let path = crate::data_layout::DataLayout::from_root(&data_dir).config_file("settings.json");
        let _lock = crate::services::permission_updates::lock_settings(&path)?;
        let mut settings = document(data_dir)?;
        if !settings[SETTINGS_KEY].is_object() {
            settings[SETTINGS_KEY] = serde_json::json!({});
        }
        settings[SETTINGS_KEY]["checkpoint"] = serde_json::to_value(self)?;
        save_document(data_dir, &settings)
    }
}

/// Whether the model is one of OpenAI's `gpt-*` models, with or without a
/// provider or vendor prefix.
pub fn is_gpt(model: &str) -> bool {
    let id = model.rsplit("::").next().unwrap_or(model);
    let id = id.rsplit('/').next().unwrap_or(id);
    id.to_ascii_lowercase().starts_with("gpt-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_beside_other_keys_and_reject_bad_values() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            CheckpointConfig::load(root.path()).unwrap(),
            CheckpointConfig::default()
        );
        save_document(root.path(), &serde_json::json!({"hooks":{"a":1}})).unwrap();
        let mut config = CheckpointConfig {
            supervisor: RoleModel {
                model: Some("proxy::gpt-6".into()),
                effort: Some("high".into()),
            },
            ..Default::default()
        };
        config.save(root.path()).unwrap();
        assert_eq!(CheckpointConfig::load(root.path()).unwrap(), config);
        assert_eq!(document(root.path()).unwrap()["hooks"]["a"], 1);
        assert_eq!(config.supervisor.selector(), Some(("proxy", "gpt-6")));

        config.operator.model = Some("bare-model".into());
        assert!(config.save(root.path()).is_err());
        config.operator = RoleModel {
            model: None,
            effort: Some("extreme".into()),
        };
        assert!(config.save(root.path()).is_err());
        config.operator.effort = None;
        config.max_calls = Some(0);
        assert!(config.save(root.path()).is_err());
        config.max_calls = Some(5);
        config.save(root.path()).unwrap();
        assert_eq!(CheckpointConfig::load(root.path()).unwrap(), config);
    }

    #[test]
    fn gpt_models_are_recognised_behind_prefixes() {
        for id in ["gpt-6.3-astra", "proxy::GPT-6", "openrouter::openai/gpt-6"] {
            assert!(is_gpt(id), "{id}");
        }
        for id in ["deepseek-v4.1-flash", "my-gpt-6", "proxy::gemini-4"] {
            assert!(!is_gpt(id), "{id}");
        }
    }
}
