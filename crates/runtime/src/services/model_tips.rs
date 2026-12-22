//! `model_tips`: working tips for models that keep making the same avoidable
//! mistakes. Only models in the saved set get them, with the first message.
use super::ServiceContext;
use crate::db::session_store::GlobalSetting;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

const SETTING: &str = "model-tips";
const TIPS: &str = include_str!("../prompt/model-tips.md");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelTips {
    pub enabled: bool,
    /// Model IDs without their provider. Each also covers the IDs it starts.
    pub models: Vec<String>,
}

impl Default for ModelTips {
    fn default() -> Self {
        Self {
            enabled: true,
            models: vec!["deepseek-v4.1".into()],
        }
    }
}

/// `opencode-go::vendor/DeepSeek-V4.1-Flash` names the model `deepseek-v4.1-flash`.
fn base(model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    let model = model.rsplit("::").next().unwrap_or_default();
    model.rsplit('/').next().unwrap_or_default().to_owned()
}

impl ModelTips {
    pub fn load(context: &ServiceContext) -> Result<Self> {
        Ok(context
            .global_setting(GlobalSetting::MachinePreference(SETTING))?
            .unwrap_or_default())
    }

    fn save(&self, context: &ServiceContext) -> Result<()> {
        context.save_global_setting(GlobalSetting::MachinePreference(SETTING), self)
    }

    pub fn describe(&self) -> String {
        let state = if self.enabled { "on" } else { "off" };
        let models = match self.models.as_slice() {
            [] => "none".into(),
            models => models.join(", "),
        };
        format!("Model tips are {state}. Models: {models}")
    }

    pub fn covers(&self, model: &str) -> bool {
        let model = base(model);
        self.enabled
            && self
                .models
                .iter()
                .any(|known| model.starts_with(known.as_str()))
    }

    /// Runs `on`, `off`, `add MODEL` or `remove MODEL`; an empty change only reads.
    pub fn change(context: &ServiceContext, change: &str) -> Result<Self> {
        let mut tips = Self::load(context)?;
        let (action, model) = change.trim().split_once(' ').unwrap_or((change.trim(), ""));
        let model = base(model);
        match (action, model.is_empty()) {
            ("", _) => return Ok(tips),
            ("on", true) => tips.enabled = true,
            ("off", true) => tips.enabled = false,
            ("add", false) => {
                if !tips.models.contains(&model) {
                    tips.models.push(model);
                }
            }
            ("remove", false) => {
                let before = tips.models.len();
                tips.models.retain(|known| *known != model);
                ensure!(tips.models.len() < before, "{model} is not in the list");
            }
            _ => bail!("Use on, off, add <model> or remove <model>"),
        }
        tips.save(context)?;
        Ok(tips)
    }

    /// `dcl config set model_tips.enabled|model_tips.models`.
    pub fn set(context: &ServiceContext, field: &str, value: &str) -> Result<()> {
        let mut tips = Self::load(context)?;
        match field {
            "enabled" => tips.enabled = value.parse().context("Expected true or false")?,
            "models" => {
                tips.models = value
                    .split(',')
                    .map(base)
                    .filter(|id| !id.is_empty())
                    .collect();
                tips.models.dedup();
            }
            _ => bail!("Expected model_tips.enabled or model_tips.models"),
        }
        tips.save(context)
    }
}

/// The block for the first user message, or nothing for a model outside the set.
pub(crate) fn reminder(context: &ServiceContext, model: &str) -> Result<Option<String>> {
    Ok(ModelTips::load(context)?.covers(model).then(|| {
        format!(
            "<system-reminder>\n<model_tips>\n{}\n</model_tips>\n</system-reminder>",
            TIPS.trim()
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_models_in_the_set_get_the_tips() {
        let dir = tempfile::tempdir().unwrap();
        let context = crate::services::session_messages::context(dir.path()).unwrap();
        let tips = |model: &str| reminder(&context, model).unwrap();
        for model in [
            "deepseek-v4.1-flash",
            "go-proxy::opencode-go/DeepSeek-V4.1-Flash",
            "deepseek-v4.1",
        ] {
            assert!(
                tips(model).unwrap().contains("<model_tips>\n# Tips"),
                "{model}"
            );
        }
        for model in ["gpt-6.3-astra", "deepseek-v4-flash", "deepseek-v4.1x/other"] {
            assert_eq!(tips(model), None, "{model}");
        }

        ModelTips::change(&context, "add go-proxy::glm-5.2").unwrap();
        assert!(tips("glm-5.2-air").is_some());
        ModelTips::change(&context, "remove glm-5.2").unwrap();
        assert_eq!(tips("glm-5.2-air"), None);
        ModelTips::change(&context, "off").unwrap();
        assert_eq!(tips("deepseek-v4.1-flash"), None);
        ModelTips::change(&context, "on").unwrap();
        ModelTips::set(&context, "models", "glm-5.2, kimi-k3").unwrap();
        assert_eq!(tips("deepseek-v4.1-flash"), None);
        assert!(tips("kimi-k3").is_some());
        for bad in ["add", "remove nothing", "maybe"] {
            assert!(ModelTips::change(&context, bad).is_err(), "{bad}");
        }
    }
}
